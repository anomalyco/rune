//! Cross-platform keyboard focus handoff state machine and per-window event inbox for hosted
//! [`NativeView`](super::NativeView) containers.
//!
//! Platform first-responder transitions (`NSWindow::makeFirstResponder:` /
//! `selectKeyViewFollowingView:` on macOS, `UIResponder::becomeFirstResponder` on iOS) must
//! execute **after** the current frame returns, never synchronously inside a commit, draw, or
//! `CATransaction` (AppKit and UIKit resign Rune's view synchronously and may invoke callbacks
//! while `RuntimeCore` or `ViewCell` is still borrowed).
//!
//! [`NativeViewFocus`] records whether Rune's own content view or a hosted [`NativeView`] slot
//! owns the platform keyboard, assigns a monotonic generation to every [`ResponderCommand`] so
//! superseded deferred commands are ignored cleanly, and guards against duplicate/bouncing
//! `TabbedOut` exits.

use std::cell::RefCell;
use std::rc::Rc;

use super::NativeViewId;

/// Direction of keyboard traversal when entering or leaving a hosted [`NativeView`](super::NativeView).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FocusDir {
    /// Forward traversal (`Tab` or programmatic `Tx::focus`): focus the first valid key view.
    #[default]
    Forward,
    /// Backward traversal (`Shift+Tab`): focus the last valid key view.
    Backward,
}

impl FocusDir {
    #[inline]
    pub(crate) const fn from_back(back: bool) -> Self {
        if back { Self::Backward } else { Self::Forward }
    }

    #[inline]
    pub(crate) const fn is_backward(self) -> bool {
        matches!(self, Self::Backward)
    }
}

/// Logical owner of the window's platform first responder across Rune and hosted native views.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum KeyboardOwner {
    /// Rune's main content view (`WinitView` on macOS, `RuneView` on iOS) holds the keyboard.
    #[default]
    Rune,
    /// A hosted [`NativeView`](super::NativeView) slot has been requested to take the platform
    /// keyboard (`confirmed: false`) or has confirmed it holds first responder (`confirmed: true`).
    Hosted { view: NativeViewId, confirmed: bool },
}

/// Deferred platform first-responder command emitted by Rune and executed on the next run-loop
/// turn after the frame unwinds.
#[cfg_attr(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")), test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResponderCommand {
    /// Give platform first responder to `view`'s first (`Forward`) or last (`Backward`) valid key
    /// view inside its host container.
    Enter { view: NativeViewId, dir: FocusDir, seq: u64 },
    /// Restore platform first responder to Rune's main content view when it currently resides in
    /// `view` (or any hosted container when `view` is `None`) or fell back to the window after a
    /// hide/detach.
    Reclaim { view: Option<NativeViewId> },
}

/// Inbound focus notification sent from a hosted platform view back to Rune's runtime.
#[cfg_attr(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")), test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlatformFocusEvent {
    /// The hosted view accepted first responder for `Enter { view, seq, .. }`.
    #[cfg_attr(all(wayland_only, not(test)), allow(dead_code))]
    Entered { view: NativeViewId, seq: u64 },
    /// The hosted view declined first responder for `Enter { view, seq, .. }` (no focusable
    /// subviews, hidden, or detached); platform restored first responder to Rune.
    Refused { view: NativeViewId, seq: u64 },
    /// The user clicked (or app code moved first responder) directly into a subview of `view`
    /// without Rune initiating `Enter`.
    #[cfg_attr(all(any(target_os = "ios", wayland_only), not(test)), allow(dead_code))]
    ClickedIn { view: NativeViewId },
    /// The user tabbed past the last key view (`Forward`) or Shift+Tabbed before the first key
    /// view (`Backward`) inside `view`.
    TabbedOut { view: NativeViewId, dir: FocusDir },
}

/// Per-window main-thread inbox of [`PlatformFocusEvent`]s produced by AppKit/UIKit callbacks
/// (or [`NativeView::tabbed_out`](super::NativeView::tabbed_out)), paired with an optional host
/// wake callback so the event loop drains events promptly.
#[derive(Default)]
pub(crate) struct FocusInbox {
    events: RefCell<Vec<PlatformFocusEvent>>,
    wake: RefCell<Option<Rc<dyn Fn()>>>,
}

impl FocusInbox {
    /// Installs or replaces the callback invoked whenever a new event enters the inbox.
    #[cfg_attr(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")), test)), allow(dead_code))]
    pub(crate) fn set_wake(&self, wake: Option<Rc<dyn Fn()>>) {
        *self.wake.borrow_mut() = wake;
    }

    /// Appends `event` and notifies the host wake callback (after releasing the `events` borrow).
    pub(crate) fn push(&self, event: PlatformFocusEvent) {
        self.events.borrow_mut().push(event);
        let wake = self.wake.borrow().clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    /// Whether the inbox has no queued events.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.events.borrow().is_empty()
    }

    /// Drains all queued events in FIFO order.
    #[cfg_attr(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")), test)), allow(dead_code))]
    pub(crate) fn take_all(&self) -> Vec<PlatformFocusEvent> {
        let mut events = self.events.borrow_mut();
        if events.is_empty() {
            return Vec::new();
        }
        std::mem::take(&mut *events)
    }

}

/// Per-window keyboard focus handoff state machine stored inside `KeyboardState`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NativeViewFocus {
    owner: KeyboardOwner,
    seq: u64,
    next_entry_dir: FocusDir,
    syncing_from_platform: bool,
    pending: Option<ResponderCommand>,
}

impl NativeViewFocus {
    /// Current keyboard owner.
    #[cfg_attr(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")), test)), allow(dead_code))]
    #[inline]
    pub(crate) const fn owner(&self) -> KeyboardOwner {
        self.owner
    }

    /// Sets the traversal direction for the very next focus entry into a hosted native view.
    #[inline]
    pub(crate) fn set_next_entry_dir(&mut self, dir: FocusDir) {
        self.next_entry_dir = dir;
    }

    /// Consumes and resets `next_entry_dir` back to [`FocusDir::Forward`].
    #[inline]
    fn take_next_entry_dir(&mut self) -> FocusDir {
        std::mem::replace(&mut self.next_entry_dir, FocusDir::Forward)
    }

    /// Whether `default_ring_owner` should suppress Rune's default outline ring on `view` because
    /// the hosted platform view has confirmed ownership of the platform keyboard.
    #[inline]
    pub(crate) fn suppresses_default_ring(&self, view: NativeViewId) -> bool {
        matches!(self.owner, KeyboardOwner::Hosted { view: cur, confirmed: true } if cur == view)
    }

    /// Takes the latest pending deferred [`ResponderCommand`], leaving `None`.
    #[cfg_attr(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")), test)), allow(dead_code))]
    #[inline]
    pub(crate) fn take_command(&mut self) -> Option<ResponderCommand> {
        self.pending.take()
    }

    /// Marks whether the surrounding `set_focus` call was triggered by an inbound platform
    /// click-in (`ClickedIn`) so `reconcile` does not echo a redundant `Enter` that would
    /// override whichever child subview the user clicked.
    #[inline]
    pub(crate) fn set_syncing_from_platform(&mut self, active: bool) {
        self.syncing_from_platform = active;
    }

    #[inline]
    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    /// Reconciles platform keyboard ownership with Rune's newly settled focused element.
    ///
    /// - `focused_view`: the occupied, reachable [`NativeViewId`] on the currently focused node,
    ///   or `None` when focus sits on a normal Rune element, an empty/blocked host, or nowhere.
    /// - `moved`: whether Rune's focus path changed during this transition.
    /// - `keep_entry`: `true` on passive commit re-syncs where focus remained on the same path
    ///   without an explicit `Tx::focus*` request.
    pub(crate) fn reconcile(
        &mut self,
        focused_view: Option<NativeViewId>,
        moved: bool,
        keep_entry: bool,
    ) {
        let dir = self.take_next_entry_dir();
        if self.syncing_from_platform {
            return;
        }
        match (self.owner, focused_view) {
            (KeyboardOwner::Hosted { view: cur, .. }, Some(next)) if cur == next => {
                // Same slot kept focus on a passive commit: leave internal subview focus alone.
                let _ = (moved, keep_entry);
            }
            (KeyboardOwner::Rune, Some(next)) => {
                // Enter when focus arrived on this host, or an explicit `Tx::focus` re-targeted
                // it (e.g. after a previous `Refused` once the app populated a focusable child).
                if moved || !keep_entry {
                    let seq = self.next_seq();
                    self.owner = KeyboardOwner::Hosted { view: next, confirmed: false };
                    self.pending = Some(ResponderCommand::Enter { view: next, dir, seq });
                }
            }
            (KeyboardOwner::Hosted { .. }, Some(next)) => {
                // Focus moved directly from one hosted slot to another (including slot swap on
                // the same element key/path).
                let seq = self.next_seq();
                self.owner = KeyboardOwner::Hosted { view: next, confirmed: false };
                self.pending = Some(ResponderCommand::Enter { view: next, dir, seq });
            }
            (KeyboardOwner::Hosted { view: old, .. }, None) => {
                let _ = self.next_seq();
                self.owner = KeyboardOwner::Rune;
                self.pending = Some(ResponderCommand::Reclaim { view: Some(old) });
            }
            (KeyboardOwner::Rune, None) => {}
        }
    }

    /// Applies [`PlatformFocusEvent::Entered`]. Returns `true` when confirmation flipped from
    /// unconfirmed to confirmed (so callers repaint if the default focus ring was visible).
    pub(crate) fn on_entered(&mut self, view: NativeViewId, seq: u64) -> bool {
        if seq != self.seq {
            return false;
        }
        if let KeyboardOwner::Hosted { view: cur, confirmed } = &mut self.owner
            && *cur == view
            && !*confirmed
        {
            *confirmed = true;
            return true;
        }
        false
    }

    /// Applies [`PlatformFocusEvent::Refused`]. Returns `true` when the active pending handoff
    /// rolled back to [`KeyboardOwner::Rune`].
    pub(crate) fn on_refused(&mut self, view: NativeViewId, seq: u64) -> bool {
        if seq != self.seq {
            return false;
        }
        if matches!(self.owner, KeyboardOwner::Hosted { view: cur, .. } if cur == view) {
            self.owner = KeyboardOwner::Rune;
            return true;
        }
        false
    }

    /// Records an accepted direct click-in into `view`, invalidating any stale in-flight command.
    pub(crate) fn on_clicked_in(&mut self, view: NativeViewId) {
        let _ = self.next_seq();
        self.owner = KeyboardOwner::Hosted { view, confirmed: true };
        self.pending = None;
    }

    /// Whether a `TabbedOut` exit reported by `view` is still current (guards against duplicate
    /// exit notifications or exits racing behind a Rune-side `Tx::focus` / modal open).
    #[inline]
    pub(crate) fn accepts_tab_out(
        &self,
        view: NativeViewId,
        focused_view: Option<NativeViewId>,
    ) -> bool {
        matches!(self.owner, KeyboardOwner::Hosted { view: cur, .. } if cur == view)
            || focused_view == Some(view)
    }

    /// Re-enters `view` from its start (`Forward`) or end (`Backward`) when it is the sole Tab
    /// stop in the active window or modal scope.
    pub(crate) fn request_wrap_self(&mut self, view: NativeViewId, dir: FocusDir) {
        let seq = self.next_seq();
        self.owner = KeyboardOwner::Hosted { view, confirmed: false };
        self.pending = Some(ResponderCommand::Enter { view, dir, seq });
    }

    /// Requests reclaiming platform first responder back to Rune's main content view.
    pub(crate) fn request_reclaim(&mut self, view: Option<NativeViewId>) {
        let _ = self.next_seq();
        self.owner = KeyboardOwner::Rune;
        self.pending = Some(ResponderCommand::Reclaim { view });
    }
}