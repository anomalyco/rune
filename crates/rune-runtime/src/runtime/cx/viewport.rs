#[cfg(any(test, feature = "test-helpers"))]
use crate::Cx;
use crate::runtime::RuntimeCore;
#[doc(hidden)] pub use rune_el::runtime::cx::viewport::*;

impl RuntimeCore {
    /// Current resolved [`ViewportMetrics`] in view points (divided by [`Cx::zoom`](crate::Cx::zoom)).
    #[inline]
    #[doc(hidden)] pub fn cx_viewport_metrics(&self) -> ViewportMetrics {
        self.host.viewport_state.resolve(
            self.cx_window_size(),
            self.host.zoom.k,
            self.host.keyboard_inset(),
            self.host.visual_viewport_y,
        )
    }

    /// Whether the last committed view (including reused memos/regions and mounted
    /// `RetainedRegion`s) read [`Cx::keyboard_inset`](crate::Cx::keyboard_inset),
    /// [`Cx::keyboard_inset_target`](crate::Cx::keyboard_inset_target), or
    /// [`Cx::visible_viewport`](crate::Cx::visible_viewport).
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn keyboard_inset_read(&self) -> bool {
        self.host.keyboard_inset_read || self.commit.retained.keyboard_inset_read()
    }

    /// Whether the web shell should suppress automatic whole-canvas `keyboardShift` for this commit
    /// (and keep iOS scroll-drift realignment active), honoring
    /// [`Cx::keyboard_shift`](crate::Cx::keyboard_shift).
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn app_handles_keyboard(&self) -> bool {
        match self.commit.defaults.keyboard_shift {
            crate::KeyboardShift::Auto => self.keyboard_inset_read(),
            crate::KeyboardShift::Enabled => false,
            crate::KeyboardShift::Disabled => true,
        }
    }

    /// Overrides the visible unoccluded viewport rect `[x, y, width, height]` in logical window
    /// points reported by [`Cx::visible_viewport`](crate::Cx::visible_viewport). Passing `None` restores the automatic
    /// derivation from host visual viewport / [`Cx::keyboard_inset`](crate::Cx::keyboard_inset) / [`Cx::window_size`](crate::Cx::window_size).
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
    /// points reported by [`Cx::unoccluded_viewport_size`](crate::Cx::unoccluded_viewport_size). Passing `None` falls back to
    /// [`Cx::window_size`](crate::Cx::window_size).
    pub fn set_unoccluded_viewport_size(&mut self, size: Option<(f32, f32)>) {
        if self.host.viewport_state.set_unoccluded(size) && self.commit.window_size_read().both() {
            self.commit.dirty = true;
        }
    }

    /// Sets whether the host currently shrank the root layout surface for the software keyboard,
    /// reported by [`Cx::keyboard_resizes_viewport`](crate::Cx::keyboard_resizes_viewport).
    pub fn set_keyboard_resizes_viewport(&mut self, resizes: bool) {
        if self.host.viewport_state.set_keyboard_resizes(resizes) && self.commit.window_size_read().both() {
            self.commit.dirty = true;
        }
    }

    /// Updates `keyboard_inset` and returns whether it changed (matching [`Self::set_keyboard_inset`]).
    #[cfg(any(target_arch = "wasm32", target_os = "windows", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn sync_keyboard_inset(&mut self, points: f32) -> bool {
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
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn sync_web_viewport_metrics(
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
    #[doc(hidden)] pub fn clear_web_resized_viewport(&mut self) {
        let u = self.host.viewport_state.set_unoccluded(None);
        let r = self.host.viewport_state.set_keyboard_resizes(false);
        if (u || r) && self.commit.window_size_read().both() {
            self.commit.dirty = true;
        }
    }
}
