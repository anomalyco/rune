//! Native drag-destination registration for window-backed overlays on macOS (AppKit) and Windows
//! (OLE).
//!
//! Overlays register only while shown, after their first presented frame, with a non-click-through
//! [`OverlayInput`] policy, and while their live view tree has at least one file or text drop
//! target. Unregistering when no target is mounted (or on `OverlayInput::None` / hide) keeps
//! overlays from intercepting drags meant for windows beneath them.

use super::*;

/// Snapshot key gating [`RuntimeCore::drop_target_kinds`] scans for a window-backed overlay's
/// native drop target. An unchanged key skips tree scans on steady and animation frames and avoids
/// retrying a failed OS registration every turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct NativeDropKey {
    #[doc(hidden)] pub commit: u64,
    #[doc(hidden)] pub modal: Option<usize>,
    #[doc(hidden)] pub text_drag_and_drop: bool,
}

impl NativeDropKey {
    #[doc(hidden)] pub fn from_runtime(rt: &RuntimeCore) -> Self {
        Self {
            commit: rt.commit_generation(),
            modal: rt.active_modal(),
            text_drag_and_drop: rt.text_drag_and_drop(),
        }
    }
}

/// Action decided when reconciling an overlay's native drop target registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum NativeDropAction {
    /// Leave the current registration unchanged.
    Keep,
    /// Register the native drop target on the overlay's live window.
    Install,
    /// Unregister the native drop target so drags pass through to windows below.
    Uninstall,
}

/// Whether an overlay may hold a native drop target: it must be shown (not hidden or fading out),
/// ready (first frame presented, or already registered across a brief occlusion), and not
/// click-through ([`OverlayInput::None`]).
#[doc(hidden)] pub fn can_register_native_drop(
    shown: bool,
    ready: bool,
    input: OverlayInput,
) -> bool {
    shown && ready && input != OverlayInput::None
}

/// Whether `OverlayCore::apply_cursor` should leave the OS cursor untouched on macOS while an
/// external drag is over the overlay, preserving AppKit's copy/move/link drag badge.
#[doc(hidden)] pub fn should_yield_cursor_to_drag(
    runtime_dragging_files: bool,
    native_drag_over: bool,
) -> bool {
    runtime_dragging_files || native_drag_over
}

/// Decides whether to install, uninstall, or keep a native drop target. Invokes `has_drop_targets`
/// only when `eligible` is true and `key` changed since the previous sync.
#[doc(hidden)] pub fn step_native_drop(
    last_key: &mut Option<NativeDropKey>,
    registered: bool,
    eligible: bool,
    key: NativeDropKey,
    has_drop_targets: impl FnOnce() -> bool,
) -> NativeDropAction {
    if !eligible {
        *last_key = None;
        return if registered {
            NativeDropAction::Uninstall
        } else {
            NativeDropAction::Keep
        };
    }
    if *last_key == Some(key) {
        return NativeDropAction::Keep;
    }
    *last_key = Some(key);
    match (registered, has_drop_targets()) {
        (false, true) => NativeDropAction::Install,
        (true, false) => NativeDropAction::Uninstall,
        _ => NativeDropAction::Keep,
    }
}

/// Native drag-destination registration held by [`OverlayCore`] on macOS and Windows.
#[cfg(any(target_os = "macos", target_os = "windows"))]
#[derive(Default)]
#[doc(hidden)] pub struct NativeDropTarget {
    #[cfg(target_os = "macos")]
    guard: Option<crate::platform::macos::drop::DropTarget>,
    #[cfg(target_os = "windows")]
    guard: Option<crate::platform::win32::drop_target::DropTarget>,
    last_key: Option<NativeDropKey>,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl NativeDropTarget {
    #[doc(hidden)] pub fn is_registered(&self) -> bool {
        self.guard.is_some()
    }

    #[doc(hidden)] pub fn install(&mut self, window: &Window) {
        #[cfg(target_os = "macos")]
        {
            self.guard = crate::platform::macos::drop::install(window);
        }
        #[cfg(target_os = "windows")]
        {
            self.guard = crate::platform::win32::drop_target::install(window);
        }
    }

    /// Unregisters the native drop target if installed. Returns true when one was removed.
    #[doc(hidden)] pub fn uninstall(&mut self, window: Option<&Window>) -> bool {
        let Some(guard) = self.guard.take() else { return false };
        #[cfg(target_os = "macos")]
        if let Some(window) = window {
            crate::platform::macos::drop::uninstall(window);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = window;
        std::mem::drop(guard);
        true
    }

    /// Clears the cached sync key and unregisters the native drop target if installed.
    #[doc(hidden)] pub fn clear(&mut self, window: Option<&Window>) -> bool {
        self.last_key = None;
        self.uninstall(window)
    }

    /// Drains queued native drag/drop steps for `window` when registered.
    #[doc(hidden)] pub fn take_steps(&self, window: &Window) -> Vec<crate::window::FileStep> {
        if self.guard.is_none() {
            return Vec::new();
        }
        #[cfg(target_os = "macos")]
        {
            crate::platform::macos::drop::take(window)
        }
        #[cfg(target_os = "windows")]
        {
            crate::platform::win32::drop_target::take(window)
        }
    }

    /// Forwards the runtime's latest hovered [`DropFeedback`](crate::el::DropFeedback) to the
    /// native drop target when registered.
    #[doc(hidden)] pub fn set_feedback(
        &self,
        window: &Window,
        feedback: Option<&crate::el::DropFeedback>,
    ) {
        if self.guard.is_none() {
            return;
        }
        #[cfg(target_os = "macos")]
        crate::platform::macos::drop::set_feedback(window, feedback);
        #[cfg(target_os = "windows")]
        crate::platform::win32::drop_target::set_feedback(window, feedback);
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl OverlayCore {
    fn native_drop_presented(&self) -> bool {
        if let Some(live) = self.surface.live() {
            return live.presented_once;
        }
        #[cfg(target_os = "windows")]
        if self.cpu.is_some() {
            return true;
        }
        false
    }

    /// Unregisters this overlay's native drop target and forgets its cached sync key.
    #[doc(hidden)] pub fn clear_native_drop_target(&mut self) -> bool {
        let window = self.live_window().cloned();
        self.drop_target.clear(window.as_deref())
    }

    /// Reconciles this overlay's native drop target with its visibility, input policy, and live
    /// view tree. Returns true when unregistering ended an active runtime file drag and queued a
    /// follow-up frame.
    #[doc(hidden)] pub fn sync_native_drop_target(&mut self, rt: &mut RuntimeCore) -> bool {
        let window = self.live_window().cloned();
        let input = self.options.input.resolved(self.interactive);
        let registered = self.drop_target.is_registered();
        let ready = self.native_drop_presented() || registered;
        let eligible = window.is_some()
            && can_register_native_drop(self.presence.shown(), ready, input);
        let key = NativeDropKey::from_runtime(rt);
        let action = step_native_drop(&mut self.drop_target.last_key, registered, eligible, key, || {
            let (files, text) = rt.drop_target_kinds();
            files || text
        });
        let end_drag = match action {
            NativeDropAction::Keep => !eligible,
            NativeDropAction::Install => {
                if let Some(window) = &window {
                    self.drop_target.install(window);
                }
                false
            }
            NativeDropAction::Uninstall => {
                self.drop_target.uninstall(window.as_deref());
                true
            }
        };
        if end_drag && rt.dragging_files() {
            rt.drag_files_leave();
            self.dirty = true;
            self.release_frame_hold();
            return true;
        }
        false
    }
}
