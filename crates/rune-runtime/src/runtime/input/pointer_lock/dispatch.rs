//! Route runtime pointer events through the window's current lock and grab state.

use std::cell::RefCell;
use std::rc::Rc;

use super::{LockEffect, LockEvent, LockPolicy, PointerDesire, RawPointerInput};
use crate::runtime::RuntimeCore;
use crate::runtime::input::action::{Action, ModifiersSnapshot};
use crate::{PointerButton, PointerButtonEvent, PointerMode};

impl RuntimeCore {
    /// Whether an element currently holds declarative pointer lock (`El::pointer_lock`).
    #[inline]
    pub fn pointer_locked(&self) -> bool {
        self.pointer.pointer_lock.is_locked()
    }

    /// Platform-applied programmatic pointer mode (`Tx::set_pointer_mode`). Always
    /// `PointerMode::FREE` when unfocused, unsupported (web, iOS, Android, overlays), or in a
    /// headless `Runtime`.
    #[inline]
    pub fn pointer_mode(&self) -> PointerMode {
        self.pointer.pointer_lock.applied_mode()
    }

    /// Programmatic pointer mode last requested via `Tx::set_pointer_mode`.
    #[inline]
    #[doc(hidden)] pub fn requested_pointer_mode(&self) -> PointerMode {
        self.pointer.pointer_lock.requested_mode()
    }

    /// Updates the requested programmatic pointer mode (idempotent when unchanged).
    #[doc(hidden)] pub fn set_pointer_mode(&mut self, mode: PointerMode) {
        if self.pointer.pointer_lock.set_programmatic(mode) {
            self.commit.dirty = true;
        }
    }

    /// Updates window focus for programmatic pointer mode (releases on blur, re-arms on return).
    #[doc(hidden)] pub fn sync_pointer_focus(&mut self, focused: bool) {
        if self.pointer.pointer_lock.set_window_focused(focused) {
            self.commit.dirty = true;
        }
    }

    /// Reports the OS-applied programmatic pointer mode back from the desktop window host.
    /// Marks the view dirty when the applied mode changed and clears any active element press/hover
    /// when entering programmatic `Locked` input diversion.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn report_applied_pointer_mode(&mut self, applied: PointerMode) {
        let diverted_before = self.diverts_pointer_input();
        if self.pointer.pointer_lock.report_applied(applied) {
            self.commit.dirty = true;
        }
        if !diverted_before && self.diverts_pointer_input() {
            self.cancel_drag();
            self.drop_press();
            self.pointer.clear_secondary();
            self.pointer.clear_tint();
            self.pointer.clear_buttons_down();
            self.pointer.hovered = None;
            self.pointer.hover_hit = None;
            self.pointer.clear_hover_cache();
            self.refresh_hover_within();
            self.refresh_link_hover(false);
            self.refresh_text_hover(false);
        }
    }

    /// Whether the cursor should be hidden by either `El::pointer_lock` or programmatic
    /// `PointerMode`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn hides_cursor(&self) -> bool {
        self.pointer.pointer_lock.hides_cursor()
    }

    /// Whether this window wants raw `DeviceEvent::MouseMotion` deltas (either `El::pointer_lock`
    /// or programmatic grabbed/hidden mode).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn wants_raw_pointer_motion(&self) -> bool {
        self.pointer.pointer_lock.wants_raw_motion()
    }

    /// Whether programmatic `Locked` mode is diverting mouse buttons and cursor position from
    /// elements.
    #[inline]
    #[doc(hidden)] pub fn diverts_pointer_input(&self) -> bool {
        self.pointer.pointer_lock.diverts_pointer_input()
    }

    /// Whether cursor coordinates are frozen (either `El::pointer_lock` or programmatic `Locked`).
    #[inline]
    #[doc(hidden)] pub fn pointer_position_locked(&self) -> bool {
        self.pointer_locked() || self.diverts_pointer_input()
    }

    /// Records a mouse button event into the raw pointer button stream while programmatic mode is
    /// taken. Returns `true` when the button event must be diverted from elements (programmatic
    /// `Locked` mode).
    #[doc(hidden)] pub fn record_raw_pointer_button(&mut self, button: PointerButton, pressed: bool) -> bool {
        if !self.pointer.pointer_lock.is_programmatic_taken() {
            return false;
        }
        self.pointer.pointer_lock.push_raw_button(button, pressed);
        self.pointer.pointer_lock.diverts_pointer_input()
    }

    /// Shares the raw pointer buffer with `Tx` when non-empty (zero cost when empty).
    #[inline]
    #[doc(hidden)] pub fn share_raw_pointer(&self) -> Option<Rc<RefCell<RawPointerInput>>> {
        self.pointer.pointer_lock.share_raw_if_nonempty()
    }

    /// Drains the summed raw mouse motion in logical points recorded while programmatic pointer
    /// mode was taken.
    #[inline]
    pub fn take_raw_pointer_motion(&mut self) -> [f32; 2] {
        self.pointer.pointer_lock.take_raw_motion()
    }

    /// Drains all raw mouse button down/up events recorded while programmatic pointer mode was
    /// taken, in arrival order.
    #[inline]
    pub fn take_raw_pointer_buttons(&mut self) -> Vec<PointerButtonEvent> {
        self.pointer.pointer_lock.take_raw_buttons()
    }

    /// Sets the host's pointer-lock grant policy (`Immediate`, `Async`, or `Unsupported`).
    #[inline]
    #[doc(hidden)] pub fn set_pointer_lock_policy(&mut self, policy: LockPolicy) {
        if self.pointer.pointer_lock.set_policy(policy) {
            self.commit.dirty = true;
        }
    }

    /// Marks whether the current host supports pointer lock capture (disabled on iOS, Android
    /// API < 26, embedded hosts, and native overlays).
    #[inline]
    #[doc(hidden)] pub fn set_pointer_lock_supported(&mut self, supported: bool) {
        let policy = if supported {
            LockPolicy::default_for_target()
        } else {
            LockPolicy::Unsupported
        };
        self.set_pointer_lock_policy(policy);
    }

    /// Returns the frozen press point while pointer position is locked, or `(x, y)` otherwise.
    #[inline]
    #[doc(hidden)] pub fn locked_point(&self, x: f32, y: f32) -> (f32, f32) {
        if self.pointer_position_locked() {
            self.pointer.pos.unwrap_or((x, y))
        } else {
            (x, y)
        }
    }

    /// The topmost drawn, allowed, non-exiting, non-disabled element with `El::pointer_lock`
    /// in this frame's hit list.
    #[doc(hidden)] pub fn pointer_lock_target(&self) -> Option<usize> {
        if !self.pointer.pointer_lock.supported() || !self.tree.has_pointer_lock {
            return None;
        }
        self.hit.find_hit(|id, r| {
            let r = self.hit_screen_rect(id, r); if r[2] <= r[0] || r[3] <= r[1] {
                return None;
            }
            let i = self.tree.slot_of_id(id)?;
            (!self.subtree_exiting(i)
                && self.allowed(i)
                && !self.node_disabled(i)
                && self.tree.node(i).handlers.get().is_some_and(|h| h.pointer_lock.is_some()))
            .then_some(i)
        })
    }

    /// Steps the declarative pointer-lock state machine and invalidates the view when
    /// `pointer_locked()` flips, so `Cx::pointer_locked()` updates.
    #[doc(hidden)] pub fn step_pointer_lock(&mut self, event: LockEvent) -> bool {
        let flipped = self.pointer.pointer_lock.step(event);
        if flipped {
            self.commit.dirty = true;
        }
        flipped
    }

    /// Synchronises declarative pointer lock with whether an eligible element currently asks for it.
    /// Returns `true` when `pointer_locked()` flipped.
    #[doc(hidden)] pub fn sync_pointer_lock(&mut self) -> bool {
        if !self.tree.has_pointer_lock && self.pointer.pointer_lock.is_off() {
            return false;
        }
        let asked = self.pointer_lock_target().is_some();
        self.step_pointer_lock(LockEvent::Asked(asked))
    }

    /// Captures declarative pointer lock (or requests an async browser grab) when a primary mouse
    /// press lands directly on the asking element.
    #[doc(hidden)] pub fn try_capture_pointer_lock(
        &mut self,
        target: usize,
        x: f32,
        y: f32,
        touch: bool,
    ) {
        if touch
            || self.pointer_locked()
            || self.pointer.pointer_lock.is_pending()
            || !self.pointer.pointer_lock.supported()
        {
            return;
        }
        let Some(lock_i) = self.pointer_lock_target() else { return };
        if target == lock_i && self.top_hit(x, y).is_none_or(|top| self.node_holds(lock_i, top)) {
            self.step_pointer_lock(LockEvent::Pressed);
        }
    }

    /// Releases an active or pending declarative pointer lock (Escape, window focus loss, or
    /// pointer cancellation). Returns `true` when the declarative lock was active (`Locked`) and
    /// released. Programmatic `PointerMode` is not released by Escape.
    #[doc(hidden)] pub fn release_pointer_lock(&mut self) -> bool {
        self.step_pointer_lock(LockEvent::Released)
    }

    /// Called by an async host (web `pointerlockchange` -> canvas, Android
    /// `onPointerCaptureChange(true)`) when the platform grants pointer lock. Returns `true` when
    /// `pointer_locked()` flipped to `true`.
    #[cfg_attr(not(any(target_arch = "wasm32", target_os = "android", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn pointer_lock_granted(&mut self) -> bool {
        self.sync_pointer_lock();
        self.step_pointer_lock(LockEvent::Granted)
    }

    /// Called by an async host (web `pointerlockchange` -> null, `pointerlockerror`, rejected
    /// promise, or Android `onPointerCaptureChange(false)` / focus loss) when the platform exits
    /// or refuses pointer lock. Returns `true` when `pointer_locked()` flipped to `false`.
    #[cfg_attr(not(any(target_arch = "wasm32", target_os = "android", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn pointer_lock_lost(&mut self) -> bool {
        self.step_pointer_lock(LockEvent::PlatformReleased)
    }

    /// Takes any declarative grab/ungrab effect owed to an async host (web, Android), syncing
    /// against the latest tree first.
    #[cfg_attr(not(any(target_arch = "wasm32", target_os = "android", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn take_pointer_lock_effect(&mut self) -> Option<LockEffect> {
        self.sync_pointer_lock();
        self.pointer.pointer_lock.take_effect()
    }

    /// Unified effective grab and active programmatic mode for desktop hosts, syncing declarative
    /// lock against the latest tree and draining any redundant declarative effect.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn pointer_grab_desire(&mut self, focused: bool) -> PointerDesire {
        self.sync_pointer_lock();
        let _ = self.pointer.pointer_lock.take_effect();
        self.pointer.pointer_lock.desire(focused)
    }

    /// Delivers a relative mouse-motion delta `(dx, dy)` in logical points while declarative
    /// pointer lock or programmatic pointer mode (grabbed or hidden) is active. Dropped when
    /// neither is active or when the delta is zero or non-finite.
    pub fn pointer_motion(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
            return;
        }
        if self.pointer.pointer_lock.is_programmatic_taken() {
            self.pointer.pointer_lock.push_raw_motion(dx, dy);
        }
        if !self.pointer_locked() {
            return;
        }
        let Some(i) = self.pointer_lock_target() else { return };
        let path = &self.tree.node(i).path;
        let current_mods = ModifiersSnapshot {
            mods: self.kbd.held_mods,
            key_modifier_state: self.kbd.key_modifier_state,
        };
        if let Some(queued) = self.frame.queue.last_queued_mut()
            && queued.mods_snapshot.is_none_or(|snap| snap == current_mods)
            && let Action::PointerLockMotion(queued_path, delta) = &mut queued.action
            && queued_path == path
        {
            delta[0] += dx;
            delta[1] += dy;
            return;
        }
        self.frame.queue.push(Action::PointerLockMotion(path.clone(), [dx, dy]));
    }
}
