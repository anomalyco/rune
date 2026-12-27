//! Dynamic native drop-target registration for window-backed overlays (macOS AppKit and
//! Windows OLE).
//!
//! Floating overlays sit above other apps, so a registered drop target intercepts drags meant for
//! windows underneath. This state machine gates `RuntimeCore::drop_target_kinds()` scans on
//! [`DropSyncKey`] (matching Wayland's `wayland::drop::binding::SyncKey`) so steady and
//! animated frames do zero tree walks, registering the overlay's window only after its first
//! visible frame has presented and while it is shown, accepts pointer input, and mounts at least
//! one drop target.

use crate::machine::Effects;
use crate::runtime::RuntimeCore;

/// Snapshot key gating `RuntimeCore::drop_target_kinds()` scans for a window-backed overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DropSyncKey {
    #[doc(hidden)] pub commit: u64,
    #[doc(hidden)] pub modal: Option<usize>,
    #[doc(hidden)] pub text_drag_and_drop: bool,
    #[doc(hidden)] pub shown: bool,
    #[doc(hidden)] pub presented: bool,
    #[doc(hidden)] pub takes_input: bool,
}

impl DropSyncKey {
    #[inline]
    #[doc(hidden)] pub fn capture(
        rt: &RuntimeCore,
        shown: bool,
        presented: bool,
        takes_input: bool,
    ) -> Self {
        Self {
            commit: rt.commit_generation(),
            modal: rt.active_modal(),
            text_drag_and_drop: rt.text_drag_and_drop(),
            shown,
            presented,
            takes_input,
        }
    }

    #[inline]
    #[doc(hidden)] pub const fn eligible(self) -> bool {
        self.shown && self.presented && self.takes_input
    }
}

/// Pure registration state of a window-backed overlay's native drop target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DropTargetState {
    /// No native drop target is registered; `last_key` records the last synced snapshot so
    /// steady frames skip tree scans and a failed install is not retried until state changes.
    Unregistered { last_key: Option<DropSyncKey> },
    /// A native drop target is currently registered on the overlay's live window.
    Registered { last_key: DropSyncKey },
}

impl Default for DropTargetState {
    fn default() -> Self {
        Self::Unregistered { last_key: None }
    }
}

impl DropTargetState {
    #[inline]
    #[doc(hidden)] pub const fn is_registered(self) -> bool {
        matches!(self, Self::Registered { .. })
    }

    /// Whether `RuntimeCore::drop_target_kinds()` must be evaluated for `key`.
    ///
    /// Returns `false` when the overlay is hidden, unpresented, or click-through
    /// (`!key.eligible()`), or when `key` matches the snapshot already synced on the current
    /// window.
    #[inline]
    #[doc(hidden)] pub fn needs_probe(self, key: DropSyncKey) -> bool {
        if !key.eligible() {
            return false;
        }
        match self {
            Self::Unregistered { last_key } => last_key != Some(key),
            Self::Registered { last_key } => last_key != key,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DropTargetEvent {
    /// Sync against `key`; `has_targets` is `RuntimeCore::drop_target_kinds()` when
    /// `needs_probe(key)` returned `true`, or `false` otherwise.
    Sync { key: DropSyncKey, has_targets: bool },
    /// Native registration failed for the current window; stay unregistered until `key` changes
    /// or the window is recreated.
    InstallFailed,
    /// The overlay hid, detached, or released its native window.
    WindowGone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DropTargetEffect {
    /// Register the native drop target on the overlay's live window.
    Install,
    /// Unregister and drop the native drop target.
    Uninstall,
    /// Clear any in-flight runtime file/text drag hover after unregistering.
    LeaveRuntimeDrag,
}

#[doc(hidden)] pub fn step(
    state: &mut DropTargetState,
    event: DropTargetEvent,
) -> Effects<DropTargetEffect> {
    match event {
        DropTargetEvent::Sync { key, has_targets } => {
            if !key.eligible() {
                return match *state {
                    DropTargetState::Unregistered { .. } => {
                        *state = DropTargetState::Unregistered { last_key: Some(key) };
                        Effects::none()
                    }
                    DropTargetState::Registered { .. } => {
                        *state = DropTargetState::Unregistered { last_key: Some(key) };
                        Effects::two(DropTargetEffect::Uninstall, DropTargetEffect::LeaveRuntimeDrag)
                    }
                };
            }
            match *state {
                DropTargetState::Unregistered { last_key } if last_key == Some(key) => {
                    Effects::none()
                }
                DropTargetState::Registered { last_key } if last_key == key => Effects::none(),
                DropTargetState::Unregistered { .. } => {
                    if has_targets {
                        *state = DropTargetState::Registered { last_key: key };
                        Effects::one(DropTargetEffect::Install)
                    } else {
                        *state = DropTargetState::Unregistered { last_key: Some(key) };
                        Effects::none()
                    }
                }
                DropTargetState::Registered { .. } => {
                    if has_targets {
                        *state = DropTargetState::Registered { last_key: key };
                        Effects::none()
                    } else {
                        *state = DropTargetState::Unregistered { last_key: Some(key) };
                        Effects::two(DropTargetEffect::Uninstall, DropTargetEffect::LeaveRuntimeDrag)
                    }
                }
            }
        }
        DropTargetEvent::InstallFailed => {
            if let DropTargetState::Registered { last_key } = *state {
                *state = DropTargetState::Unregistered { last_key: Some(last_key) };
            }
            Effects::none()
        }
        DropTargetEvent::WindowGone => {
            let was_registered = state.is_registered();
            *state = DropTargetState::Unregistered { last_key: None };
            if was_registered {
                Effects::one(DropTargetEffect::Uninstall)
            } else {
                Effects::none()
            }
        }
    }
}

/// Evaluates `state` against `rt`, querying `rt.drop_target_kinds()` only when
/// [`DropTargetState::needs_probe`] returns `true`, and returns the effects for the host to run.
#[doc(hidden)] pub fn sync_state(
    state: &mut DropTargetState,
    rt: &RuntimeCore,
    shown: bool,
    presented: bool,
    takes_input: bool,
    has_window: bool,
) -> Effects<DropTargetEffect> {
    if !has_window {
        return step(state, DropTargetEvent::WindowGone);
    }
    let key = DropSyncKey::capture(rt, shown, presented, takes_input);
    let has_targets = state.needs_probe(key) && {
        let (files, text) = rt.drop_target_kinds();
        files || text
    };
    step(state, DropTargetEvent::Sync { key, has_targets })
}

/// Native drop-target guard and sync state owned by [`crate::overlay::OverlayCore`] on macOS and
/// Windows.
#[cfg(any(target_os = "macos", target_os = "windows"))]
#[derive(Default)]
#[doc(hidden)] pub struct OverlayDropTarget {
    state: DropTargetState,
    #[cfg(target_os = "macos")]
    native: Option<crate::platform::macos::drop::DropTarget>,
    #[cfg(target_os = "windows")]
    native: Option<crate::platform::win32::drop_target::DropTarget>,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl OverlayDropTarget {
    #[inline]
    #[doc(hidden)] pub fn is_registered(&self) -> bool {
        self.native.is_some()
    }

    /// Syncs the native drop target with `rt`, returning `true` when an active runtime file/text
    /// drag hover should be cleared because the target was unregistered.
    #[doc(hidden)] pub fn sync(
        &mut self,
        window: Option<&winit::window::Window>,
        rt: &RuntimeCore,
        shown: bool,
        presented: bool,
        takes_input: bool,
    ) -> bool {
        let mut leave_drag = false;
        for effect in sync_state(&mut self.state, rt, shown, presented, takes_input, window.is_some()) {
            match effect {
                DropTargetEffect::Install => {
                    let installed = window.and_then(|w| {
                        #[cfg(target_os = "macos")]
                        { crate::platform::macos::drop::install(w) }
                        #[cfg(target_os = "windows")]
                        { crate::platform::win32::drop_target::install(w) }
                    });
                    if installed.is_some() {
                        self.native = installed;
                    } else {
                        let _ = step(&mut self.state, DropTargetEvent::InstallFailed);
                    }
                }
                DropTargetEffect::Uninstall => self.uninstall_native(window),
                DropTargetEffect::LeaveRuntimeDrag => leave_drag = true,
            }
        }
        leave_drag
    }

    fn uninstall_native(&mut self, window: Option<&winit::window::Window>) {
        #[cfg(target_os = "macos")]
        if let Some(target) = self.native.take() {
            if let Some(window) = window {
                crate::platform::macos::drop::uninstall(window, target);
            } else {
                drop(target);
            }
        }
        #[cfg(target_os = "windows")]
        {
            let _ = window;
            self.native.take();
        }
    }

    /// Unregisters any installed native drop target and clears the cached sync snapshot so a
    /// subsequent show or recreated window re-probes `rt.drop_target_kinds()`.
    #[doc(hidden)] pub fn uninstall(&mut self, window: Option<&winit::window::Window>) {
        let _ = step(&mut self.state, DropTargetEvent::WindowGone);
        self.uninstall_native(window);
    }
}
