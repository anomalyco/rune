//! Stable pre-keyboard layout viewport and visible unoccluded viewport metrics on [`Cx`] and
//! [`Runtime`](crate::Runtime).
use super::*;

/// Normalizes a viewport coordinate or dimension: non-finite and negative values clamp to `+0.0`.
#[inline]
fn clean_dim(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

/// Sanitizes a `[x, y, width, height]` rectangle in window points.
#[inline]
fn sanitize_rect(rect: [f32; 4]) -> [f32; 4] {
    rect.map(clean_dim)
}

/// Sanitizes a `(width, height)` size pair in window points.
#[inline]
fn sanitize_size((w, h): (f32, f32)) -> (f32, f32) {
    (clean_dim(w), clean_dim(h))
}

/// Resolved pre-keyboard layout size and visible unoccluded viewport rectangle in view points
/// (already divided by [`Cx::zoom`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ViewportMetrics {
    /// Visible unoccluded rectangle `[x, y, width, height]` inside `window_size`, in view points.
    pub(crate) visible: [f32; 4],
    /// Stable pre-keyboard layout viewport `(width, height)` in view points.
    pub(crate) unoccluded: (f32, f32),
    /// Whether the host already shrank `window_size` to accommodate the software keyboard.
    pub(crate) keyboard_resizes: bool,
}

impl ViewportMetrics {
    /// Default unoccluded metrics where the visible and pre-keyboard viewports match `size`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn from_window_size(size: (f32, f32)) -> Self {
        let (w, h) = sanitize_size(size);
        Self {
            visible: [0.0, 0.0, w, h],
            unoccluded: (w, h),
            keyboard_resizes: false,
        }
    }
}

/// Host-supplied viewport overrides in logical window points (before [`Cx::zoom`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct HostViewportState {
    /// Explicit visible unoccluded rectangle `[x, y, width, height]` in window points when
    /// `FLAG_HAS_VISIBLE` is set (canonical `[0.0; 4]` when absent).
    visible: [f32; 4],
    /// Stable pre-keyboard layout viewport `(width, height)` in window points when
    /// `FLAG_HAS_UNOCCLUDED` is set (canonical `(0.0, 0.0)` when absent).
    unoccluded: (f32, f32),
    /// Packed presence and `keyboard_resizes` bits.
    flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<HostViewportState>() <= 28);

impl HostViewportState {
    const FLAG_HAS_VISIBLE: u8 = 1 << 0;
    const FLAG_HAS_UNOCCLUDED: u8 = 1 << 1;
    const FLAG_KEYBOARD_RESIZES: u8 = 1 << 2;

    #[inline]
    fn visible(&self) -> Option<[f32; 4]> {
        (self.flags & Self::FLAG_HAS_VISIBLE != 0).then_some(self.visible)
    }

    #[inline]
    fn unoccluded(&self) -> Option<(f32, f32)> {
        (self.flags & Self::FLAG_HAS_UNOCCLUDED != 0).then_some(self.unoccluded)
    }

    #[inline]
    fn keyboard_resizes(&self) -> bool {
        self.flags & Self::FLAG_KEYBOARD_RESIZES != 0
    }

    /// Resolves current [`ViewportMetrics`] in view points (divided by `zoom`).
    ///
    /// Precedence for `visible`:
    /// 1. Explicit `self.visible` override (clamped within `window_size`).
    /// 2. Host `visual_viewport_y` vertical band `(top, bottom)` when finite and non-empty.
    /// 3. Overlay `keyboard_inset` subtracted from the bottom of `window_size`.
    /// 4. Full layout viewport `[0.0, 0.0, window_size.0, window_size.1]`.
    #[inline]
    pub(crate) fn resolve(
        &self,
        window_size: (f32, f32),
        zoom: f32,
        keyboard_inset: f32,
        visual_viewport_y: Option<(f32, f32)>,
    ) -> ViewportMetrics {
        let k = if zoom.is_finite() && zoom > 1e-3 { zoom } else { 1.0 };
        let (win_w, win_h) = sanitize_size(window_size);
        let visible = if let Some([rx, ry, rw, rh]) = self.visible() {
            let x = (clean_dim(rx) / k).min(win_w);
            let y = (clean_dim(ry) / k).min(win_h);
            let w = (clean_dim(rw) / k).min((win_w - x).max(0.0));
            let h = (clean_dim(rh) / k).min((win_h - y).max(0.0));
            [clean_dim(x), clean_dim(y), clean_dim(w), clean_dim(h)]
        } else if let Some((top, bottom)) = visual_viewport_y
            && top.is_finite()
            && bottom.is_finite()
            && bottom > top
        {
            let y = (clean_dim(top) / k).min(win_h);
            let vis_bottom = (clean_dim(bottom) / k).min(win_h);
            [0.0, clean_dim(y), win_w, clean_dim(vis_bottom - y)]
        } else if keyboard_inset.is_finite() && keyboard_inset > 0.0 {
            [0.0, 0.0, win_w, clean_dim(win_h - keyboard_inset / k)]
        } else {
            [0.0, 0.0, win_w, win_h]
        };
        let unoccluded = match self.unoccluded() {
            Some((uw, uh)) => (clean_dim(uw) / k, clean_dim(uh) / k),
            None => (win_w, win_h),
        };
        ViewportMetrics {
            visible,
            unoccluded,
            keyboard_resizes: self.keyboard_resizes(),
        }
    }

    pub(crate) fn set_visible(&mut self, rect: Option<[f32; 4]>) -> bool {
        let next = rect.map(sanitize_rect);
        if self.visible() == next {
            return false;
        }
        match next {
            Some(v) => {
                self.visible = v;
                self.flags |= Self::FLAG_HAS_VISIBLE;
            }
            None => {
                self.visible = [0.0; 4];
                self.flags &= !Self::FLAG_HAS_VISIBLE;
            }
        }
        true
    }

    pub(crate) fn set_unoccluded(&mut self, size: Option<(f32, f32)>) -> bool {
        let next = size.map(sanitize_size);
        if self.unoccluded() == next {
            return false;
        }
        match next {
            Some(v) => {
                self.unoccluded = v;
                self.flags |= Self::FLAG_HAS_UNOCCLUDED;
            }
            None => {
                self.unoccluded = (0.0, 0.0);
                self.flags &= !Self::FLAG_HAS_UNOCCLUDED;
            }
        }
        true
    }

    pub(crate) fn set_keyboard_resizes(&mut self, resizes: bool) -> bool {
        if self.keyboard_resizes() == resizes {
            return false;
        }
        if resizes {
            self.flags |= Self::FLAG_KEYBOARD_RESIZES;
        } else {
            self.flags &= !Self::FLAG_KEYBOARD_RESIZES;
        }
        true
    }
}

impl CxCore {
    #[inline]
    pub(crate) fn keyboard_inset(&self) -> f32 {
        self.keyboard_inset_read.set(true);
        self.keyboard_inset
    }

    #[inline]
    pub(crate) fn keyboard_inset_target(&self) -> f32 {
        self.keyboard_inset_read.set(true);
        self.keyboard_inset_target
    }

    #[inline]
    pub(crate) fn visible_viewport(&self) -> [f32; 4] {
        self.note_window_read(WindowSizeRead::BOTH);
        self.keyboard_inset_read.set(true);
        crate::memo::read_visible_viewport(self.viewport_metrics.visible);
        self.viewport_metrics.visible
    }

    #[inline]
    pub(crate) fn unoccluded_viewport_size(&self) -> (f32, f32) {
        self.note_window_read(WindowSizeRead::BOTH);
        crate::memo::read_unoccluded_viewport_size(self.viewport_metrics.unoccluded);
        self.viewport_metrics.unoccluded
    }

    #[inline]
    pub(crate) fn keyboard_resizes_viewport(&self) -> bool {
        self.note_window_read(WindowSizeRead::BOTH);
        crate::memo::read_keyboard_resizes_viewport(self.viewport_metrics.keyboard_resizes);
        self.viewport_metrics.keyboard_resizes
    }
}

impl RuntimeCore {
    /// Current resolved [`ViewportMetrics`] in view points (divided by [`Cx::zoom`]).
    #[inline]
    pub(in crate::runtime) fn cx_viewport_metrics(&self) -> ViewportMetrics {
        self.host.viewport_state.resolve(
            self.cx_window_size(),
            self.host.zoom.k,
            self.host.keyboard_inset(),
            self.host.visual_viewport_y,
        )
    }

    /// Whether the view has read [`Cx::keyboard_inset`] or [`Cx::visible_viewport`], signaling
    /// that the app manages keyboard-aware layout itself rather than relying on whole-canvas shift.
    #[cfg(any(target_arch = "wasm32", test))]
    #[inline]
    pub(crate) fn keyboard_inset_read(&self) -> bool {
        self.host.keyboard_inset_read.get()
    }

    /// Overrides the visible unoccluded viewport rect `[x, y, width, height]` in logical window
    /// points reported by [`Cx::visible_viewport`]. Passing `None` restores the automatic
    /// derivation from host visual viewport / [`Cx::keyboard_inset`] / [`Cx::window_size`].
    pub fn set_visible_viewport(&mut self, rect: Option<[f32; 4]>) {
        if self.host.viewport_state.set_visible(rect) {
            if self.commit.window_size_read().both() {
                self.commit.dirty = true;
            } else if self.tree.has_above {
                self.commit.relayout = true;
            }
        }
    }

    /// Overrides the stable pre-keyboard layout viewport size `(width, height)` in logical window
    /// points reported by [`Cx::unoccluded_viewport_size`]. Passing `None` falls back to
    /// [`Cx::window_size`].
    pub fn set_unoccluded_viewport_size(&mut self, size: Option<(f32, f32)>) {
        if self.host.viewport_state.set_unoccluded(size) && self.commit.window_size_read().both() {
            self.commit.dirty = true;
        }
    }

    /// Sets whether the host currently shrank the root layout surface for the software keyboard,
    /// reported by [`Cx::keyboard_resizes_viewport`].
    pub fn set_keyboard_resizes_viewport(&mut self, resizes: bool) {
        if self.host.viewport_state.set_keyboard_resizes(resizes) && self.commit.window_size_read().both() {
            self.commit.dirty = true;
        }
    }

    /// Updates `keyboard_inset` and returns whether it changed (matching [`Self::set_keyboard_inset`]).
    #[cfg(any(target_arch = "wasm32", target_os = "windows", test))]
    pub(crate) fn sync_keyboard_inset(&mut self, points: f32) -> bool {
        if !self.host.set_keyboard_inset(points) {
            return false;
        }
        self.commit.dirty = true;
        if self.host.keyboard_inset() > 0.0 {
            self.edit.caret_follow = true;
        }
        true
    }

    /// Applies web visual/pre-keyboard viewport geometry, dirtying the view only when a value
    /// changed and the last committed view read any viewport metric. Returns whether it dirtied.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn sync_web_viewport_metrics(
        &mut self,
        visual_viewport_y: Option<(f32, f32)>,
        unoccluded: Option<(f32, f32)>,
        keyboard_resizes: bool,
    ) -> bool {
        let mut changed = false;
        let visual_y_changed = self.host.visual_viewport_y != visual_viewport_y;
        if visual_y_changed {
            self.host.visual_viewport_y = visual_viewport_y;
            changed = true;
        }
        changed |= self.host.viewport_state.set_unoccluded(unoccluded);
        changed |= self.host.viewport_state.set_keyboard_resizes(keyboard_resizes);
        if changed && self.commit.window_size_read().both() {
            self.commit.dirty = true;
            return true;
        }
        if visual_y_changed && self.tree.has_above {
            self.commit.relayout = true;
            return true;
        }
        false
    }

    /// Clears `resizes-content` baseline overrides when the host surface rotates or expands back
    /// before the DOM `resize` event arrives.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn clear_web_resized_viewport(&mut self) {
        let u = self.host.viewport_state.set_unoccluded(None);
        let r = self.host.viewport_state.set_keyboard_resizes(false);
        if (u || r) && self.commit.window_size_read().both() {
            self.commit.dirty = true;
        }
    }
}

#[cfg(test)]
#[path = "viewport_tests.rs"]
mod tests;
