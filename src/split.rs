//! A split is a reversible view of a set of tabs. Terminal ownership and order stay on
//! the workspace, so changing a layout never clones, restarts or closes a session.

use std::ops::Range;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    Columns,
    Rows,
    #[default]
    #[serde(other)]
    Grid,
}

impl Layout {
    pub fn columns(self, count: usize) -> usize {
        match self {
            Self::Columns => count,
            Self::Rows => usize::from(count != 0),
            Self::Grid => (count as f64).sqrt().ceil() as usize,
        }
    }

    /// Column-major order. Three tabs place the first on the left with two on its right.
    /// The same division is used by the live workspace and the layout preview.
    pub fn ranges(self, count: usize) -> impl ExactSizeIterator<Item = Range<usize>> {
        let cols = self.columns(count);
        (0..cols).map(move |c| c * count / cols..(c + 1) * count / cols)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Columns,
    Rows(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Divider {
    pub axis: Axis,
    pub index: usize,
}
impl Divider {
    pub fn key(self) -> String {
        match self.axis {
            Axis::Columns if self.index == 0 => "divider".into(),
            Axis::Columns => format!("divider-{}", self.index),
            Axis::Rows(c) => format!("divider-{c}-row-{}", self.index),
        }
    }
    pub fn vertical(self) -> bool {
        self.axis == Axis::Columns
    }
}

/// Relative weights in a column or row. The first vector is the horizontal axis,
/// followed by the independent vertical axes. All-equal weights need no storage.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Sizes(Vec<Vec<u32>>);

const UNIT: u32 = 1000;
pub const MIN_WIDTH: f32 = 208.;
pub const MIN_HEIGHT: f32 = 118.;

impl Sizes {
    fn index(axis: Axis) -> usize {
        match axis {
            Axis::Columns => 0,
            Axis::Rows(i) => i + 1,
        }
    }
    pub fn weight(&self, axis: Axis, slot: usize) -> u32 {
        self.0
            .get(Self::index(axis))
            .and_then(|v| v.get(slot))
            .copied()
            .unwrap_or(UNIT)
    }
    fn get(&self, divider: Divider) -> [u32; 2] {
        [
            self.weight(divider.axis, divider.index),
            self.weight(divider.axis, divider.index + 1),
        ]
    }
    fn set(&mut self, divider: Divider, pair: [u32; 2]) {
        let slot = Self::index(divider.axis);
        if slot >= self.0.len() {
            self.0.resize(slot + 1, vec![])
        }
        let values = &mut self.0[slot];
        let end = divider.index + 2;
        if end > values.len() {
            values.resize(end, UNIT)
        }
        values[divider.index..end].copy_from_slice(&pair);
        if self.0.iter().flatten().all(|n| *n == UNIT) {
            self.0.clear()
        }
    }
    fn valid(&self, layout: Layout, len: usize) -> bool {
        let expected =
            std::iter::once(layout.columns(len)).chain(layout.ranges(len).map(|r| r.len()));
        self.0.len() <= layout.columns(len) + 1
            && self.0.iter().zip(expected).all(|(row, n)| {
                row.len() <= n
                    && row.iter().all(|&x| x >= UNIT / 4)
                    && row.iter().map(|&x| u64::from(x)).sum::<u64>()
                        == row.len() as u64 * u64::from(UNIT)
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group<Id> {
    pub members: Vec<Id>,
    pub focus: Id,
    #[serde(default)]
    pub layout: Layout,
    #[serde(default)]
    pub sizes: Sizes,
    #[serde(default)]
    pub zoomed: bool,
}
impl<Id: Copy + Eq> Group<Id> {
    pub fn new(members: Vec<Id>, preferred: Id, layout: Layout) -> Self {
        debug_assert!(members.len() >= 2);
        let focus = if members.contains(&preferred) {
            preferred
        } else {
            members[0]
        };
        Self {
            members,
            focus,
            layout,
            sizes: Sizes::default(),
            zoomed: false,
        }
    }
    pub fn remove(&mut self, id: Id) {
        let Some(index) = self.members.iter().position(|m| *m == id) else {
            return;
        };
        self.members.remove(index);
        if self.focus == id && !self.members.is_empty() {
            self.focus = self.members[index.min(self.members.len() - 1)];
        }
        self.sizes = Sizes::default();
    }
}
impl<Id: Eq> Group<Id> {
    /// Persist daemon IDs or recover local IDs. A missing session does not dissolve
    /// the remaining group. Never let a malformed state mount the same PTY twice.
    pub fn translate<Other: Eq + Clone>(
        &self,
        mut map: impl FnMut(&Id) -> Option<Other>,
    ) -> Option<Group<Other>> {
        let mut members = Vec::new();
        let mut focus = None;
        for id in &self.members {
            let Some(mapped) = map(id) else { continue };
            if members.contains(&mapped) {
                continue;
            }
            if *id == self.focus {
                focus = Some(mapped.clone())
            }
            members.push(mapped);
        }
        if members.len() < 2 {
            return None;
        }
        let sizes = if members.len() == self.members.len()
            && self.sizes.valid(self.layout, members.len())
        {
            self.sizes.clone()
        } else {
            Sizes::default()
        };
        Some(Group {
            focus: focus.unwrap_or_else(|| members[0].clone()),
            members,
            layout: self.layout,
            sizes,
            zoomed: self.zoomed,
        })
    }
    pub fn count_on(&self, axis: Axis) -> usize {
        match axis {
            Axis::Columns => self.layout.columns(self.members.len()),
            Axis::Rows(c) => self
                .layout
                .ranges(self.members.len())
                .nth(c)
                .map_or(0, |r| r.len()),
        }
    }
    pub fn fits(&self, width: f32, height: f32) -> bool {
        let cols = self.layout.columns(self.members.len());
        let rows = self.members.len().div_ceil(cols.max(1));
        !self.zoomed
            && (cols == 1 || width >= cols as f32 * MIN_WIDTH + (cols - 1) as f32)
            && (rows == 1 || height >= rows as f32 * MIN_HEIGHT + (rows - 1) as f32)
    }
    pub fn resize_start(&self, divider: Divider, extent: f32) -> DragStart {
        let n = self.count_on(divider.axis);
        let pair = self.sizes.get(divider);
        let total = (0..n)
            .map(|i| self.sizes.weight(divider.axis, i) as f32)
            .sum::<f32>();
        let per_point = total / (extent - n.saturating_sub(1) as f32).max(1.);
        let minimum = if divider.vertical() {
            MIN_WIDTH
        } else {
            MIN_HEIGHT
        };
        DragStart {
            divider,
            pair,
            per_point,
            minimum: (minimum * per_point).ceil() as u32,
        }
    }
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn restore_pair(&mut self, percent: u8) {
        let n = u32::from(percent.clamp(30, 70)) * 20;
        self.sizes.set(
            Divider {
                axis: Axis::Columns,
                index: 0,
            },
            [n, 2 * UNIT - n],
        );
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DragStart {
    pub divider: Divider,
    pair: [u32; 2],
    per_point: f32,
    minimum: u32,
}
impl DragStart {
    pub fn apply(self, sizes: &mut Sizes, offset: f32) {
        let sum = self.pair[0] + self.pair[1];
        // A neighbouring drag or window resize can leave a member under the new
        // soft limit. Starting a drag must not move the divider by itself.
        let limit = (sum / 10 * 3).max(UNIT / 4).max(self.minimum).min(sum / 2);
        let low = limit.min(self.pair[0]);
        let high = (sum - limit).max(self.pair[0]);
        let left = (self.pair[0] as f32 + offset * self.per_point)
            .round()
            .clamp(low as f32, high as f32) as u32;
        sizes.set(self.divider, [left, sum - left]);
    }
    pub fn reset(self, sizes: &mut Sizes) {
        let sum = self.pair[0] + self.pair[1];
        sizes.set(self.divider, [sum / 2, sum - sum / 2]);
    }
    pub fn restore(self, sizes: &mut Sizes) {
        sizes.set(self.divider, self.pair)
    }
}

/// A placeholder is only materialised after confirmation. Cancel never spawns a shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Tab(usize),
    New(usize),
}

pub struct Draft {
    pub options: Vec<Choice>,
    pub selected: Vec<Choice>,
    pub layout: Layout,
    pub editing: Option<usize>,
    pub error: Option<String>,
}
impl Choice {
    pub fn picker_key(self) -> String {
        match self {
            Self::Tab(id) => format!("pick-tab-{id}"),
            Self::New(id) => format!("pick-new-{id}"),
        }
    }
}

impl Draft {
    pub fn toggle(&mut self, choice: Choice) {
        if let Some(index) = self.selected.iter().position(|v| *v == choice) {
            self.selected.remove(index);
        } else if self.options.contains(&choice) {
            self.selected.push(choice);
        }
        self.error = None;
    }
    pub fn add(&mut self) {
        let choice = Choice::New(self.options.len());
        self.options.push(choice);
        self.selected.push(choice);
        self.error = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_and_layouts_cover_every_selected_tab_exactly_once() {
        for n in 0..=48 {
            for layout in [Layout::Grid, Layout::Columns, Layout::Rows] {
                let ranges: Vec<_> = layout.ranges(n).collect();
                assert_eq!(ranges.len(), layout.columns(n));
                assert!(ranges.iter().all(|r| !r.is_empty()));
                assert_eq!(
                    ranges.into_iter().flatten().collect::<Vec<_>>(),
                    (0..n).collect::<Vec<_>>()
                );
            }
        }
        assert_eq!(Layout::Grid.ranges(3).collect::<Vec<_>>(), [0..1, 1..3]);
    }

    #[test]
    fn invalid_proportions_duplicate_ids_and_lost_terminals_recover_safely() {
        let mut group = Group::new(vec![3, 1, 2], 1, Layout::Columns);
        group.sizes = Sizes(vec![vec![2800, 2000]]);
        let recovered = group.translate(|id| Some(*id)).unwrap();
        assert_eq!(recovered.sizes, Sizes::default());
        group.sizes = Sizes(vec![vec![1300, 700]]);
        let complete = group.translate(|id| Some(id.to_string())).unwrap();
        assert_eq!(complete.focus, "1");
        assert_eq!(complete.sizes, group.sizes);
        let partial = group.translate(|&id| (id != 1).then_some(id)).unwrap();
        assert_eq!(partial.members, [3, 2]);
        assert_eq!(partial.focus, 3);
        assert_eq!(partial.sizes, Sizes::default());
        group.members.push(3);
        assert_eq!(group.translate(|id| Some(*id)).unwrap().members, [3, 1, 2]);
        assert!(group.translate(|_| Some(1)).is_none());
    }

    #[test]
    fn moving_multiple_dividers_preserves_totals_and_starts_without_a_jump() {
        let mut group = Group::new(vec![4, 6, 7], 4, Layout::Columns);
        let handle = |index| Divider {
            axis: Axis::Columns,
            index,
        };
        assert!(!group.fits(625., 500.));
        assert!(group.fits(626., 500.));
        for i in [1, 0, 1, 0, 1] {
            let before = group.sizes.clone();
            let drag = group.resize_start(handle(i), 2600.);
            drag.apply(&mut group.sizes, 0.);
            for col in 0..3 {
                assert_eq!(
                    before.weight(Axis::Columns, col),
                    group.sizes.weight(Axis::Columns, col)
                );
            }
            drag.apply(&mut group.sizes, -800.);
            assert!(group.sizes.valid(group.layout, 3));
        }
        let mut narrow = Group::new(vec![1, 2], 2, Layout::Columns);
        let drag = narrow.resize_start(handle(0), 430.);
        drag.apply(&mut narrow.sizes, -90.);
        assert!(narrow.sizes.weight(Axis::Columns, 0) >= 969);
        drag.restore(&mut narrow.sizes);
        assert_eq!(narrow.sizes, Sizes::default());
    }
}
