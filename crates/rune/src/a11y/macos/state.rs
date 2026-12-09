//! State machine and window registry for macOS `NSApplication` lazy accessibility
//! activation (`AXManualAccessibility` and `AXEnhancedUserInterface`).
//!
//! Kept free of Objective-C so all transition rules and `AccessibilityLink` fan-out
//! compile and run in unit tests on every platform.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use super::super::{Inbox, Shared};

/// The two `NSApplication` accessibility attributes assistive and window-management
/// clients set to request lazy accessibility activation on macOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum AppAxAttr {
    /// `AXManualAccessibility` (Electron-style clients, Raycast, Rectangle, UI automation).
    ManualAccessibility,
    /// `AXEnhancedUserInterface` (VoiceOver, Voice Control, Zoom, assistive tools).
    EnhancedUserInterface,
}

/// App-level lazy accessibility activation mode driven by `NSApplication` attributes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AppAxMode {
    /// Neither attribute is set and no system AT client holds a deferred deactivation.
    #[default]
    Lazy,
    /// At least one of `AXManualAccessibility` or `AXEnhancedUserInterface` is `true`.
    Active {
        manual: bool,
        enhanced: bool,
    },
    /// Both attributes returned to `false`, but a system AT client (`NSWorkspace`
    /// VoiceOver or Switch Control) was still active at the time, keeping windows
    /// active until the workspace reports no active AT client.
    HeldByWorkspaceAt,
}

impl AppAxMode {
    /// Current boolean value reported by `accessibilityAttributeValue:` for `attr`.
    pub(crate) const fn value(self, attr: AppAxAttr) -> bool {
        match self {
            Self::Active { manual, enhanced } => match attr {
                AppAxAttr::ManualAccessibility => manual,
                AppAxAttr::EnhancedUserInterface => enhanced,
            },
            Self::Lazy | Self::HeldByWorkspaceAt => false,
        }
    }

    /// Whether app-level accessibility is currently active for open and newly created windows.
    pub(crate) const fn is_active(self) -> bool {
        !matches!(self, Self::Lazy)
    }
}

/// Inputs to the app-level macOS accessibility state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AppAxEvent {
    /// A client called `-[NSApplication accessibilitySetValue:forAttribute:]`.
    SetAttr {
        attr: AppAxAttr,
        enabled: bool,
        /// True when `NSWorkspace` reports VoiceOver or Switch Control active.
        workspace_at_active: bool,
    },
    /// `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification` arrived.
    WorkspaceChanged {
        /// True when `NSWorkspace` reports VoiceOver or Switch Control active.
        workspace_at_active: bool,
    },
}

/// Side effect emitted when app-level accessibility transitions between inactive and active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AppAxEffect {
    /// Activate all currently mounted windows and overlays.
    ActivateAll,
    /// Deactivate mounted windows that were not independently pinned by a direct `NSView` query.
    DeactivateUnpinned,
}

/// Advances `mode` on `event`, returning an effect only on inactive <-> active edges.
pub(crate) fn step(mode: &mut AppAxMode, event: AppAxEvent) -> Option<AppAxEffect> {
    match (*mode, event) {
        (AppAxMode::Lazy, AppAxEvent::SetAttr { attr, enabled: true, .. }) => {
            *mode = AppAxMode::Active {
                manual: attr == AppAxAttr::ManualAccessibility,
                enhanced: attr == AppAxAttr::EnhancedUserInterface,
            };
            Some(AppAxEffect::ActivateAll)
        }
        (AppAxMode::Lazy, AppAxEvent::SetAttr { enabled: false, .. } | AppAxEvent::WorkspaceChanged { .. }) => None,

        (AppAxMode::Active { manual, enhanced }, AppAxEvent::SetAttr { attr, enabled, workspace_at_active }) => {
            let (next_manual, next_enhanced) = match attr {
                AppAxAttr::ManualAccessibility => (enabled, enhanced),
                AppAxAttr::EnhancedUserInterface => (manual, enabled),
            };
            if next_manual || next_enhanced {
                *mode = AppAxMode::Active { manual: next_manual, enhanced: next_enhanced };
                None
            } else if workspace_at_active {
                *mode = AppAxMode::HeldByWorkspaceAt;
                None
            } else {
                *mode = AppAxMode::Lazy;
                Some(AppAxEffect::DeactivateUnpinned)
            }
        }
        (AppAxMode::Active { .. }, AppAxEvent::WorkspaceChanged { .. }) => None,

        (AppAxMode::HeldByWorkspaceAt, AppAxEvent::SetAttr { attr, enabled: true, .. }) => {
            *mode = AppAxMode::Active {
                manual: attr == AppAxAttr::ManualAccessibility,
                enhanced: attr == AppAxAttr::EnhancedUserInterface,
            };
            None
        }
        (
            AppAxMode::HeldByWorkspaceAt,
            AppAxEvent::SetAttr { enabled: false, workspace_at_active: false, .. }
            | AppAxEvent::WorkspaceChanged { workspace_at_active: false },
        ) => {
            *mode = AppAxMode::Lazy;
            Some(AppAxEffect::DeactivateUnpinned)
        }
        (
            AppAxMode::HeldByWorkspaceAt,
            AppAxEvent::SetAttr { enabled: false, workspace_at_active: true, .. }
            | AppAxEvent::WorkspaceChanged { workspace_at_active: true },
        ) => None,
    }
}

struct WindowEntry {
    id: u64,
    shared: Weak<Shared>,
    direct_view_active: Arc<AtomicBool>,
}

#[derive(Default)]
struct RegistryInner {
    mode: AppAxMode,
    next_id: u64,
    windows: Vec<WindowEntry>,
}

/// Process-wide (or test-isolated) registry connecting `NSApplication` accessibility
/// attribute toggles to all live macOS window and overlay `AccessibilityLink`s.
#[derive(Default)]
pub(crate) struct AppAxRegistry {
    inner: Mutex<RegistryInner>,
}

/// Keeps a window registered in [`AppAxRegistry`] until its macOS `Adapter` drops.
pub(crate) struct WindowRegistration {
    registry: Weak<AppAxRegistry>,
    id: u64,
}

impl Drop for WindowRegistration {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            let mut inner = registry.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.windows.retain(|entry| entry.id != self.id && entry.shared.strong_count() > 0);
        }
    }
}

impl AppAxRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Registers a window or overlay's [`Shared`] inbox. If app-level accessibility is already
    /// active, pushes an immediate activation wake after releasing the registry lock.
    pub(crate) fn register(
        self: &Arc<Self>,
        shared: &Arc<Shared>,
    ) -> (WindowRegistration, Arc<AtomicBool>) {
        let direct_view_active = Arc::new(AtomicBool::new(false));
        let (id, activate_now) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.windows.retain(|entry| entry.shared.strong_count() > 0);
            inner.next_id = inner.next_id.wrapping_add(1);
            let id = inner.next_id;
            inner.windows.push(WindowEntry {
                id,
                shared: Arc::downgrade(shared),
                direct_view_active: Arc::clone(&direct_view_active),
            });
            (id, inner.mode.is_active())
        };
        if activate_now {
            shared.push(Inbox::activate);
        }
        (
            WindowRegistration { registry: Arc::downgrade(self), id },
            direct_view_active,
        )
    }

    /// Records a direct `NSView` accessibility query (`ActivationHandler::request_initial_tree`).
    /// Only pins the window when app-level accessibility is currently [`AppAxMode::Lazy`], so
    /// a client that sets `AXManualAccessibility = YES` and then queries `NSView` can still
    /// deactivate cleanly when it resets `AXManualAccessibility = NO`.
    pub(crate) fn note_direct_view_activation(&self, direct_view_active: &AtomicBool) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.mode.is_active() {
            direct_view_active.store(true, Ordering::Release);
        }
    }

    /// Applies an `NSApplication` attribute update and notifies affected windows outside the lock.
    pub(crate) fn set_attr(&self, attr: AppAxAttr, enabled: bool, workspace_at_active: bool) {
        self.apply_event(AppAxEvent::SetAttr { attr, enabled, workspace_at_active });
    }

    /// Re-evaluates deferred deactivation after `NSWorkspace` accessibility options change.
    pub(crate) fn workspace_changed(&self, workspace_at_active: bool) {
        self.apply_event(AppAxEvent::WorkspaceChanged { workspace_at_active });
    }

    /// Current boolean value of `attr`.
    pub(crate) fn attr_value(&self, attr: AppAxAttr) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.mode.value(attr)
    }

    /// Whether app-level accessibility is currently active.
    #[cfg(test)]
    pub(crate) fn is_active(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.mode.is_active()
    }

    /// Current live registered window count (for tests).
    #[cfg(test)]
    pub(crate) fn registered_count(&self) -> usize {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.windows.retain(|entry| entry.shared.strong_count() > 0);
        inner.windows.len()
    }

    fn apply_event(&self, event: AppAxEvent) {
        let (effect, targets): (Option<AppAxEffect>, Vec<Arc<Shared>>) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let effect = step(&mut inner.mode, event);
            inner.windows.retain(|entry| entry.shared.strong_count() > 0);
            let targets = match effect {
                Some(AppAxEffect::ActivateAll) => inner
                    .windows
                    .iter()
                    .filter_map(|entry| entry.shared.upgrade())
                    .collect(),
                Some(AppAxEffect::DeactivateUnpinned) => inner
                    .windows
                    .iter()
                    .filter(|entry| !entry.direct_view_active.load(Ordering::Acquire))
                    .filter_map(|entry| entry.shared.upgrade())
                    .collect(),
                None => Vec::new(),
            };
            (effect, targets)
        };
        match effect {
            Some(AppAxEffect::ActivateAll) => {
                for shared in targets {
                    shared.push(Inbox::activate);
                }
            }
            Some(AppAxEffect::DeactivateUnpinned) => {
                for shared in targets {
                    shared.push(Inbox::deactivate);
                }
            }
            None => {}
        }
    }
}
