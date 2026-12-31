//! Declarative pointer-lock (`El::pointer_lock`) routing for the Android [`PageStack`].

use crate::runtime::LockEffect;

use super::PageStack;

impl PageStack {
    /// Enables (`LockPolicy::Async`, API 26+) or disables (`LockPolicy::Unsupported`, API < 26)
    /// declarative pointer lock for pages in this stack.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn set_pointer_lock_supported(&mut self, supported: bool) {
        self.env.pointer_lock_supported = supported;
        self.sync_top_env();
    }

    /// Cancels an active mouse pointer stream on the top page (preserving pending/active pointer lock).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn cancel_pointer(&mut self) {
        if let Some(top) = self.top_page_mut() {
            top.cancel_pointer();
        }
    }

    /// Delivers a pointer hover exit to the top page (preserving the press point while lock is pending).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn pointer_leave(&mut self) {
        if let Some(top) = self.top_page_mut() {
            top.pointer_leave();
        }
    }

    /// Delivers a decoded relative pointer delta `(dx, dy)` in logical dp to the top page.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn pointer_motion(&mut self, dx: f32, dy: f32) {
        if let Some(top) = self.top_page_mut() {
            top.pointer_motion(dx, dy);
        }
    }

    /// Reports `View.onPointerCaptureChange(captured)` (or focus-loss / pre-API-26 refusal) to
    /// the top page. Returns `true` when `pointer_locked()` flipped.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn pointer_capture_changed(&mut self, captured: bool) -> bool {
        if !captured {
            self.pending_pointer_ungrab = false;
        }
        if let Some(top) = self.top_page_mut() {
            top.pointer_capture_changed(captured)
        } else {
            if captured {
                self.pending_pointer_ungrab = true;
            }
            false
        }
    }

    /// Drains a pending [`LockEffect`] owed to `RuneView.setPointerCapture(boolean)`, including
    /// an `Ungrab` left behind when a previously active page was pushed behind, hidden, or closed.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn take_pointer_lock_effect(&mut self) -> Option<LockEffect> {
        let ungrab = std::mem::take(&mut self.pending_pointer_ungrab);
        let top = self.top_page_mut().and_then(|p| p.take_pointer_lock_effect());
        match (ungrab, top) {
            (true, None) => Some(LockEffect::Ungrab),
            (_, effect) => effect,
        }
    }

    /// Clears any active or pending pointer lock when detaching from a `RuneView` for a
    /// configuration change (the outgoing view releases its own capture during teardown).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn clear_pointer_capture_for_detach(&mut self) {
        let _ = self.pointer_capture_changed(false);
        let _ = self.take_pointer_lock_effect();
    }
}
