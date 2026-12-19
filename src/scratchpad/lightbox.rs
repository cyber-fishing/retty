//! Interactive full-viewport Lightbox state for Scratchpad AI images and Mermaid diagrams.
//!
//! Designed so large screenshots and wide diagrams are always readable and draggable:
//! - Opens cleanly fitted inside the viewport with space reserved for the bottom control pill.
//! - Plain mouse wheel (as well as `Ctrl/Cmd + wheel` and trackpad pinch) zooms smoothly
//!   about the pointer; `Shift + wheel` or horizontal scroll pans.
//! - Left-click drag pans smoothly in all four directions (even at fit scale) with generous
//!   edge margins so every corner can always be brought into the center of the viewport.
//! - Supports `1:1` actual pixels, `Fit`, double-click detail toggle, arrow-key panning, and
//!   click-on-scrim dismiss (only when not dragged).

use std::cell::Cell;

use rune::{Drag, Key, KeyEvent, MagnifyEvent, Phase, WheelEvent};

/// Reserve space at the bottom for the floating control pill and around edges.
const SIDE_MARGIN: f32 = 28.0;
const TOP_MARGIN: f32 = 44.0;
const BOTTOM_BAR_RESERVE: f32 = 84.0;
const MAX_SCALE: f32 = 8.0;
const ZOOM_STEP: f32 = 1.25;
const KEY_PAN_STEP: f32 = 84.0;
const DRAG_CLICK_SLOP: f32 = 4.0;

#[derive(Clone, Debug)]
pub struct LightboxState {
    initialized: Cell<bool>,
    scale: Cell<f32>,
    pan: Cell<[f32; 2]>,
    viewport: Cell<[f32; 2]>,
    natural: Cell<[f32; 2]>,
    dragging: bool,
    drag_origin_pan: [f32; 2],
    drag_moved: bool,
    down_on_backdrop: bool,
}

impl Default for LightboxState {
    fn default() -> Self {
        Self::new()
    }
}

impl LightboxState {
    pub fn new() -> Self {
        Self {
            initialized: Cell::new(false),
            scale: Cell::new(1.0),
            pan: Cell::new([0.0, 0.0]),
            viewport: Cell::new([960.0, 640.0]),
            natural: Cell::new([320.0, 240.0]),
            dragging: false,
            drag_origin_pan: [0.0, 0.0],
            drag_moved: false,
            down_on_backdrop: false,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn dragging(&self) -> bool {
        self.dragging
    }

    #[cfg(test)]
    pub fn scale(&self) -> f32 {
        self.scale.get()
    }

    pub fn level_percent(&self) -> u32 {
        (self.scale.get() * 100.0).round().clamp(1.0, 9999.0) as u32
    }

    #[cfg(test)]
    pub fn pan(&self) -> [f32; 2] {
        self.pan.get()
    }

    /// Scale factor that fits the entire `natural` image inside the safe content area
    /// (never enlarging small images above `1.0` on initial fit).
    pub fn fit_scale(&self) -> f32 {
        let vp = self.viewport.get();
        let nat = self.natural.get();
        let avail_w = (vp[0] - 2.0 * SIDE_MARGIN).max(40.0);
        let avail_h = (vp[1] - TOP_MARGIN - BOTTOM_BAR_RESERVE).max(40.0);
        let nw = nat[0].max(1.0);
        let nh = nat[1].max(1.0);
        (avail_w / nw).min(avail_h / nh).min(1.0).clamp(0.05, 1.0)
    }

    fn min_scale(&self) -> f32 {
        (self.fit_scale() * 0.5).clamp(0.05, 0.25)
    }

    /// Updates viewport & natural dimensions each frame (safe from immutable `view`).
    /// When `natural` is `None` (async decode still in progress), leaves `initialized` false
    /// so the true image dimensions trigger `fit_scale()` on the exact frame they arrive.
    pub fn sync_metrics(&self, viewport: [f32; 2], natural: Option<[f32; 2]>) {
        let mut vp = self.viewport.get();
        if viewport[0].is_finite() && viewport[0] > 1.0 {
            vp[0] = viewport[0];
        }
        if viewport[1].is_finite() && viewport[1] > 1.0 {
            vp[1] = viewport[1];
        }
        self.viewport.set(vp);

        if let Some(nat_in) = natural {
            let mut nat = self.natural.get();
            if nat_in[0].is_finite() && nat_in[0] > 1.0 {
                nat[0] = nat_in[0];
            }
            if nat_in[1].is_finite() && nat_in[1] > 1.0 {
                nat[1] = nat_in[1];
            }
            self.natural.set(nat);

            if !self.initialized.get() {
                self.scale.set(self.fit_scale());
                self.pan.set([0.0, 0.0]);
                self.initialized.set(true);
            } else {
                self.clamp_pan();
            }
        } else {
            self.clamp_pan();
        }
    }

    fn content_center(&self) -> [f32; 2] {
        let vp = self.viewport.get();
        let usable_h = (vp[1] - BOTTOM_BAR_RESERVE + TOP_MARGIN).max(80.0);
        [vp[0] * 0.5, usable_h * 0.5]
    }

    /// Drawn `[x, y, width, height]` of the media inside the overlay viewport.
    pub fn image_rect(&self) -> [f32; 4] {
        let nat = self.natural.get();
        let s = self.scale.get();
        let pan = self.pan.get();
        let w = (nat[0] * s).max(1.0);
        let h = (nat[1] * s).max(1.0);
        let center = self.content_center();
        let x = center[0] - w * 0.5 + pan[0];
        let y = center[1] - h * 0.5 + pan[1];
        [x, y, w, h]
    }

    pub fn hits_image(&self, at: [f32; 2]) -> bool {
        let [x, y, w, h] = self.image_rect();
        at[0] >= x && at[0] <= x + w && at[1] >= y && at[1] <= y + h
    }

    fn clamp_pan(&self) {
        let vp = self.viewport.get();
        let nat = self.natural.get();
        let s = self.scale.get();
        let w = (nat[0] * s).max(1.0);
        let h = (nat[1] * s).max(1.0);
        // Generous bounds: user can always drag every corner past the viewport center
        // while keeping at least a grab-handle strip of the image visible inside the screen.
        let keep_x = (w * 0.25).min(96.0);
        let keep_y = (h * 0.25).min(96.0);
        let max_x = ((vp[0] + w) * 0.5 - keep_x).max(0.0);
        let max_y = ((vp[1] + h) * 0.5 - keep_y).max(0.0);
        let p = self.pan.get();
        self.pan
            .set([p[0].clamp(-max_x, max_x), p[1].clamp(-max_y, max_y)]);
    }

    pub fn zoom_at(&mut self, factor: f32, pointer: [f32; 2]) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let old = self.scale.get();
        let next = (old * factor).clamp(self.min_scale(), MAX_SCALE);
        if (next - old).abs() < 1e-5 {
            return;
        }
        let ratio = next / old;
        let center = self.content_center();
        let ax = if pointer[0].is_finite() {
            pointer[0] - center[0]
        } else {
            0.0
        };
        let ay = if pointer[1].is_finite() {
            pointer[1] - center[1]
        } else {
            0.0
        };
        let p = self.pan.get();
        self.scale.set(next);
        self.pan
            .set([ax - (ax - p[0]) * ratio, ay - (ay - p[1]) * ratio]);
        self.clamp_pan();
    }

    pub fn zoom_in(&mut self) {
        let center = self.content_center();
        self.zoom_at(ZOOM_STEP, center);
    }

    pub fn zoom_out(&mut self) {
        let center = self.content_center();
        self.zoom_at(1.0 / ZOOM_STEP, center);
    }

    pub fn zoom_fit(&mut self) {
        self.scale.set(self.fit_scale());
        self.pan.set([0.0, 0.0]);
        self.clamp_pan();
    }

    /// Switches to 1:1 original pixels (`100%`). For tall screenshots taller than the
    /// viewport, aligns the top edge neatly near `TOP_MARGIN` so reading starts at the top.
    pub fn zoom_actual(&mut self) {
        self.scale.set(1.0);
        let vp = self.viewport.get();
        let h = self.natural.get()[1];
        let avail_h = (vp[1] - TOP_MARGIN - BOTTOM_BAR_RESERVE).max(40.0);
        let center = self.content_center();
        let y = if h > avail_h {
            TOP_MARGIN + h * 0.5 - center[1]
        } else {
            0.0
        };
        self.pan.set([0.0, y]);
        self.clamp_pan();
    }

    pub fn toggle_detail(&mut self, pointer: [f32; 2]) {
        let fit = self.fit_scale();
        if (self.scale.get() - fit).abs() > 0.04 {
            self.zoom_fit();
        } else {
            let target = if fit < 0.72 { 1.0 } else { 2.0 };
            self.zoom_at(target / self.scale.get().max(0.05), pointer);
        }
    }

    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        let mut p = self.pan.get();
        if dx.is_finite() {
            p[0] += dx;
        }
        if dy.is_finite() {
            p[1] += dy;
        }
        self.pan.set(p);
        self.clamp_pan();
    }

    /// Handles pointer drag on the Lightbox canvas. Returns `true` iff the user clicked
    /// the dark backdrop without dragging (requesting close).
    pub fn on_drag(&mut self, drag: &Drag) -> bool {
        self.on_drag_step(
            drag.phase,
            drag.x,
            drag.y,
            drag.dx,
            drag.dy,
            drag.clicks,
            drag.cancelled(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_drag_step(
        &mut self,
        phase: Phase,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        clicks: u32,
        cancelled: bool,
    ) -> bool {
        let at = [x, y];
        match phase {
            Phase::Down => {
                self.dragging = true;
                self.drag_origin_pan = self.pan.get();
                self.drag_moved = false;
                self.down_on_backdrop = !self.hits_image(at);
                false
            }
            Phase::Move => {
                if !self.dragging {
                    return false;
                }
                if dx.hypot(dy) >= DRAG_CLICK_SLOP {
                    self.drag_moved = true;
                }
                if self.drag_moved {
                    self.pan
                        .set([self.drag_origin_pan[0] + dx, self.drag_origin_pan[1] + dy]);
                    self.clamp_pan();
                }
                false
            }
            Phase::Up => {
                let was_moved = self.drag_moved;
                let was_backdrop = self.down_on_backdrop;
                self.dragging = false;
                self.drag_moved = false;
                self.down_on_backdrop = false;
                if cancelled || was_moved {
                    return false;
                }
                if clicks >= 2 && !was_backdrop {
                    self.toggle_detail(at);
                    return false;
                }
                was_backdrop && !self.hits_image(at)
            }
        }
    }

    /// Plain wheel and `Ctrl/Cmd + wheel` zoom about the pointer; `Shift + wheel` or
    /// pure horizontal scrolling pans smoothly.
    pub fn on_wheel(&mut self, ev: WheelEvent) {
        if !ev.dx.is_finite() || !ev.dy.is_finite() {
            return;
        }
        let pan_gesture = ev.mods.shift
            || (ev.dx.abs() > ev.dy.abs() && ev.dx.abs() > 0.5 && !ev.mods.ctrl && !ev.mods.cmd);
        if pan_gesture {
            let (dx, dy) = if ev.mods.shift && ev.dx.abs() < 0.5 {
                (ev.dy, 0.0)
            } else {
                (ev.dx, ev.dy)
            };
            self.pan_by(dx, dy);
        } else if ev.dy.abs() > 0.01 {
            // Positive wheel dy scrolls down (zoom out), negative scrolls up (zoom in).
            let factor = (-ev.dy.clamp(-80.0, 80.0) / 160.0).exp();
            self.zoom_at(factor, [ev.x, ev.y]);
        }
    }

    pub fn on_magnify(&mut self, ev: MagnifyEvent) {
        if !ev.delta.is_finite() {
            return;
        }
        let factor = (1.0 + ev.delta.clamp(-0.5, 0.5)).max(0.2);
        self.zoom_at(factor, [ev.x, ev.y]);
    }

    /// Handles keyboard zoom, pan, fit, 1:1, and Escape.
    /// Returns `Some(true)` to close Lightbox, `Some(false)` when consumed, `None` otherwise.
    pub fn on_key(&mut self, ev: &KeyEvent) -> Option<bool> {
        match &ev.key {
            Key::Escape => Some(true),
            Key::Up => {
                self.pan_by(0.0, KEY_PAN_STEP);
                Some(false)
            }
            Key::Down => {
                self.pan_by(0.0, -KEY_PAN_STEP);
                Some(false)
            }
            Key::Left => {
                self.pan_by(KEY_PAN_STEP, 0.0);
                Some(false)
            }
            Key::Right => {
                self.pan_by(-KEY_PAN_STEP, 0.0);
                Some(false)
            }
            Key::Text(t) if !ev.mods.alt && !ev.mods.cmd && !ev.mods.ctrl => match t.as_str() {
                "+" | "=" => {
                    self.zoom_in();
                    Some(false)
                }
                "-" | "_" => {
                    self.zoom_out();
                    Some(false)
                }
                "0" => {
                    self.zoom_fit();
                    Some(false)
                }
                "1" => {
                    self.zoom_actual();
                    Some(false)
                }
                _ => None,
            },
            Key::Command(c) if !ev.mods.alt => match c {
                '+' | '=' => {
                    self.zoom_in();
                    Some(false)
                }
                '-' | '_' => {
                    self.zoom_out();
                    Some(false)
                }
                '0' => {
                    self.zoom_fit();
                    Some(false)
                }
                '1' => {
                    self.zoom_actual();
                    Some(false)
                }
                _ => None,
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_image_opens_fitted_and_supports_wheel_zoom_actual_size_and_free_drag() {
        let mut lb = LightboxState::new();
        // Async frame before decode finishes must not lock in fallback scale.
        lb.sync_metrics([1000.0, 700.0], None);
        lb.sync_metrics([1000.0, 700.0], Some([2400.0, 1600.0]));
        // Opens fitted so the entire image is visible immediately.
        let r = lb.image_rect();
        assert!(r[2] <= 1000.0 && r[3] <= 700.0);
        let fit = lb.scale();
        assert!(fit < 0.5);

        // Plain wheel zoom increases scale without requiring Ctrl.
        lb.on_wheel(WheelEvent::new(0.0, -60.0).at(500.0, 320.0));
        assert!(lb.scale() > fit);

        // 1:1 actual size shows true 2400x1600 pixels aligned cleanly at top.
        lb.zoom_actual();
        assert_eq!(lb.level_percent(), 100);
        let actual_rect = lb.image_rect();
        assert!((actual_rect[2] - 2400.0).abs() < 1.0);
        assert!((actual_rect[1] - TOP_MARGIN).abs() < 2.0);

        // Dragging pans the image smoothly and never closes the lightbox.
        let pan_before = lb.pan();
        assert!(!lb.on_drag_step(Phase::Down, 500.0, 300.0, 0.0, 0.0, 1, false));
        assert!(!lb.on_drag_step(Phase::Move, 320.0, 180.0, -180.0, -120.0, 1, false));
        assert!(!lb.on_drag_step(Phase::Up, 320.0, 180.0, -180.0, -120.0, 1, false));
        assert!((lb.pan()[0] - (pan_before[0] - 180.0)).abs() < 1.0);
        assert!((lb.pan()[1] - (pan_before[1] - 120.0)).abs() < 1.0);

        // Arrow keys pan smoothly and Escape requests close.
        assert_eq!(lb.on_key(&KeyEvent::from(Key::Right)), Some(false));
        assert_eq!(lb.on_key(&KeyEvent::from(Key::Escape)), Some(true));
    }

    #[test]
    fn backdrop_click_closes_while_dragged_fit_image_pans_without_closing() {
        let mut lb = LightboxState::new();
        lb.sync_metrics([1000.0, 700.0], Some([400.0, 300.0]));
        assert_eq!(lb.level_percent(), 100);

        // Dragging even at fit scale moves the image cleanly without closing!
        let center = lb.content_center();
        assert!(!lb.on_drag_step(Phase::Down, center[0], center[1], 0.0, 0.0, 1, false));
        assert!(!lb.on_drag_step(
            Phase::Move,
            center[0] + 60.0,
            center[1] + 40.0,
            60.0,
            40.0,
            1,
            false,
        ));
        assert!(!lb.on_drag_step(
            Phase::Up,
            center[0] + 60.0,
            center[1] + 40.0,
            60.0,
            40.0,
            1,
            false,
        ));
        assert!((lb.pan()[0] - 60.0).abs() < 1.0);

        // Clicking empty dark corner outside image closes Lightbox.
        assert!(!lb.on_drag_step(Phase::Down, 10.0, 10.0, 0.0, 0.0, 1, false));
        assert!(lb.on_drag_step(Phase::Up, 10.0, 10.0, 0.0, 0.0, 1, false));
    }
}
