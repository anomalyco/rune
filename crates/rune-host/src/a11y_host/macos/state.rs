//! State machine and window registry for macOS `NSApplication` lazy accessibility
//! activation (`AXManualAccessibility` and `AXEnhancedUserInterface`).
//!
//! Kept free of Objective-C so all transition rules and `AccessibilityLink` fan-out
//! compile and run in unit tests on every platform.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use crate::machine::Effects;
use crate::time::Instant;

use crate::a11y::{Inbox, Shared};

/// Idle duration without incoming `NSAccessibility` queries before a `Lazy`-mode direct-view
/// activation lease expires and deactivates the accessibility tree.
#[doc(hidden)] pub const IDLE_DEACTIVATE_DURATION: Duration = Duration::from_secs(30);

/// Mode of the per-window macOS direct-view (`Lazy` mode) idle-deactivation lease.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum DirectViewLease {
    /// Window is inactive or owned by app-level `AppAxMode` (`AXManualAccessibility` /
    /// `AXEnhancedUserInterface`); no idle timer is armed.
    #[default]
    Inactive,
    /// Window was activated by a direct `NSView` accessibility query while `AppAxMode::Lazy`.
    /// Holds a one-shot wake deadline at `due`; when `now >= due`, the adapter probes
    /// `last_ax_query_elapsed`, `NSWorkspace` assistive tech, and `AppAxMode`.
    Leased { due: Instant },
    /// A due lease probe observed `NSWorkspace` VoiceOver or Switch Control active while
    /// `AppAxMode::Lazy`. No background timer stays armed (`deadline() == None`); future
    /// workspace display-option notifications or active turns re-check lazily at most once per
    /// [`IDLE_DEACTIVATE_DURATION`].
    HeldByWorkspaceAt { next_check: Instant },
}

impl DirectViewLease {
    /// One-shot wake deadline for an active direct-view lease, or `None` when inactive or
    /// deferred by an active system assistive client.
    #[inline]
    #[doc(hidden)] pub fn deadline(&self) -> Option<Instant> {
        match *self {
            Self::Leased { due } => Some(due),
            Self::Inactive | Self::HeldByWorkspaceAt { .. } => None,
        }
    }
}

/// Inputs to [`step_direct_view_lease`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DirectViewEvent {
    /// Direct `NSView` activation was observed while `AppAxMode::Lazy`.
    Activated { now: Instant },
    /// `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification` fired; re-evaluate any
    /// deferred [`DirectViewLease::HeldByWorkspaceAt`] lease on the next turn.
    WorkspaceOptionsChanged { now: Instant },
    /// End-of-turn check (`sync_core` / `sync_immediate`).
    Turn { now: Instant },
    /// Probe saw an incoming `NSAccessibility` query `elapsed` ago
    /// (`elapsed < IDLE_DEACTIVATE_DURATION`); extend the one-shot deadline by the remaining window.
    Renewed { now: Instant, elapsed: Duration },
    /// Probe saw `NSWorkspace` VoiceOver or Switch Control active; disarm the background timer
    /// until workspace options change or the next lazy active-turn check.
    DeferredByWorkspaceAt { now: Instant },
    /// Lease expired and deactivated, ownership transferred to `AppAxMode`, or window deactivated.
    Disarmed,
}

/// Side effect emitted by [`step_direct_view_lease`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DirectViewEffect {
    /// Probe `last_ax_query_elapsed`, `workspace_at_active`, and `AppAxMode` now.
    CheckLease,
}

/// Pure transition for [`DirectViewLease`].
#[doc(hidden)] pub fn step_direct_view_lease(
    state: &mut DirectViewLease,
    event: DirectViewEvent,
) -> Effects<DirectViewEffect> {
    match event {
        DirectViewEvent::Activated { now } => {
            *state = DirectViewLease::Leased { due: now + IDLE_DEACTIVATE_DURATION };
            Effects::none()
        }
        DirectViewEvent::WorkspaceOptionsChanged { now } => {
            if matches!(*state, DirectViewLease::HeldByWorkspaceAt { .. }) {
                *state = DirectViewLease::Leased { due: now };
            }
            Effects::none()
        }
        DirectViewEvent::Turn { now } => match *state {
            DirectViewLease::Inactive => Effects::none(),
            DirectViewLease::Leased { due } if now >= due => {
                Effects::one(DirectViewEffect::CheckLease)
            }
            DirectViewLease::HeldByWorkspaceAt { next_check } if now >= next_check => {
                Effects::one(DirectViewEffect::CheckLease)
            }
            DirectViewLease::Leased { .. } | DirectViewLease::HeldByWorkspaceAt { .. } => {
                Effects::none()
            }
        },
        DirectViewEvent::Renewed { now, elapsed } => {
            let remaining = IDLE_DEACTIVATE_DURATION
                .saturating_sub(elapsed)
                .max(Duration::from_millis(1));
            *state = DirectViewLease::Leased { due: now + remaining };
            Effects::none()
        }
        DirectViewEvent::DeferredByWorkspaceAt { now } => {
            *state = DirectViewLease::HeldByWorkspaceAt {
                next_check: now + IDLE_DEACTIVATE_DURATION,
            };
            Effects::none()
        }
        DirectViewEvent::Disarmed => {
            *state = DirectViewLease::Inactive;
            Effects::none()
        }
    }
}

/// Result of attempting to expire a window's direct-view pin under [`AppAxRegistry`]'s lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DirectViewExpireResult {
    /// `AppAxMode` is `Lazy` and `direct_view_active` cleared `true -> false`.
    Expired,
    /// `AppAxMode` is pinned (`Active` or `HeldByWorkspaceAt`); any stale direct-view pin was
    /// cleared so a subsequent `AppAxMode -> Lazy` transition deactivates the window cleanly.
    OwnedByAppAx,
    /// Window was not direct-view pinned (already cleared or registry dropped).
    NotPinned,
}

/// Outcome of polling a macOS direct-view idle lease at a host turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LeaseTickOutcome {
    /// Lease is inactive or not yet due.
    NotDue,
    /// Probe ran and kept the tree active (recent AX query, workspace AT active, or `AppAxMode`
    /// pinned).
    KeptActive,
    /// Lease expired in `AppAxMode::Lazy` with `!workspace_at_active` and `>= 30 s` idle:
    /// `direct_view_active` was cleared, `lease` was disarmed, and `Inbox::deactivate` was
    /// pushed to `shared`.
    Deactivated,
}

/// The two `NSApplication` accessibility attributes assistive and window-management
/// clients set to request lazy accessibility activation on macOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub enum AppAxAttr {
    /// `AXManualAccessibility` (Electron-style clients, Raycast, Rectangle, UI automation).
    ManualAccessibility,
    /// `AXEnhancedUserInterface` (VoiceOver, Voice Control, Zoom, assistive tools).
    EnhancedUserInterface,
}

/// App-level lazy accessibility activation mode driven by `NSApplication` attributes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum AppAxMode {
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
    #[doc(hidden)] pub const fn value(self, attr: AppAxAttr) -> bool {
        match self {
            Self::Active { manual, enhanced } => match attr {
                AppAxAttr::ManualAccessibility => manual,
                AppAxAttr::EnhancedUserInterface => enhanced,
            },
            Self::Lazy | Self::HeldByWorkspaceAt => false,
        }
    }

    /// Whether app-level accessibility is currently active for open and newly created windows.
    #[doc(hidden)] pub const fn is_active(self) -> bool {
        !matches!(self, Self::Lazy)
    }
}

/// Inputs to the app-level macOS accessibility state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum AppAxEvent {
    /// A client called `-[NSApplication accessibilitySetValue:forAttribute:]`.
    SetAttr {
        attr: AppAxAttr,
        enabled: bool,
        /// True when `NSWorkspace` reports VoiceOver or Switch Control active.
        workspace_at_active: bool,
    },
    /// `NSWorkspace` accessibility display options or VoiceOver / Switch Control KVO state changed.
    WorkspaceChanged {
        /// True when `NSWorkspace` reports VoiceOver or Switch Control active.
        workspace_at_active: bool,
        /// True when `NSWorkspace` reports VoiceOver active.
        voiceover_active: bool,
    },
}

/// Side effect emitted when app-level accessibility transitions between inactive and active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum AppAxEffect {
    /// Activate mounted windows and overlays not already pinned by a direct `NSView` query.
    ActivateUnpinned,
    /// Deactivate mounted windows that were not independently pinned by a direct `NSView` query.
    DeactivateUnpinned,
}

/// Advances `mode` on `event`, returning an effect only on inactive <-> active edges.
#[doc(hidden)] pub fn step(mode: &mut AppAxMode, event: AppAxEvent) -> Option<AppAxEffect> {
    match (*mode, event) {
        (AppAxMode::Lazy, AppAxEvent::SetAttr { attr, enabled: true, .. }) => {
            *mode = AppAxMode::Active {
                manual: attr == AppAxAttr::ManualAccessibility,
                enhanced: attr == AppAxAttr::EnhancedUserInterface,
            };
            Some(AppAxEffect::ActivateUnpinned)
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
            | AppAxEvent::WorkspaceChanged { workspace_at_active: false, .. },
        ) => {
            *mode = AppAxMode::Lazy;
            Some(AppAxEffect::DeactivateUnpinned)
        }
        (
            AppAxMode::HeldByWorkspaceAt,
            AppAxEvent::SetAttr { enabled: false, workspace_at_active: true, .. }
            | AppAxEvent::WorkspaceChanged { workspace_at_active: true, .. },
        ) => None,
    }
}

#[doc(hidden)] pub struct WindowEntry {
    id: u64,
    #[doc(hidden)] pub shared: Weak<Shared>,
    #[doc(hidden)] pub direct_view_active: Arc<AtomicBool>,
}

#[derive(Default)]
#[doc(hidden)] pub struct RegistryInner {
    #[doc(hidden)] pub mode: AppAxMode,
    /// Last observed `NSWorkspace.isVoiceOverEnabled` state; flips wake registered windows even
    /// while `mode` stays `Lazy`, `Active { enhanced: true, .. }`, or `HeldByWorkspaceAt`.
    voiceover_active: bool,
    next_id: u64,
    #[doc(hidden)] pub windows: Vec<WindowEntry>,
}

/// Process-wide (or test-isolated) registry connecting `NSApplication` accessibility
/// attribute toggles to all live macOS window and overlay `AccessibilityLink`s.
#[derive(Default)]
#[doc(hidden)] pub struct AppAxRegistry {
    #[doc(hidden)] pub inner: Mutex<RegistryInner>,
}

/// Keeps a window registered in [`AppAxRegistry`] until its macOS `Adapter` drops.
#[doc(hidden)] pub struct WindowRegistration {
    #[doc(hidden)] pub registry: Weak<AppAxRegistry>,
    id: u64,
}

impl WindowRegistration {
    /// Atomically checks `AppAxMode` under the owning registry lock, clears `direct_view_active`,
    /// and queues `Inbox::deactivate` before releasing the lock (waking outside the lock).
    #[doc(hidden)] pub fn try_expire_direct_view(
        &self,
        direct_view_active: &AtomicBool,
        shared: &Shared,
    ) -> DirectViewExpireResult {
        let Some(registry) = self.registry.upgrade() else {
            return DirectViewExpireResult::NotPinned;
        };
        registry.try_expire_direct_view(direct_view_active, shared)
    }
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
    #[doc(hidden)] pub fn new() -> Self {
        Self::default()
    }

    /// Registers a window or overlay's [`Shared`] inbox. If app-level accessibility is already
    /// active, pushes an immediate activation wake after releasing the registry lock.
    #[doc(hidden)] pub fn register(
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
            let active = inner.mode.is_active();
            if active {
                shared.enqueue(Inbox::activate);
            }
            (id, active)
        };
        if activate_now {
            shared.wake();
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
    #[doc(hidden)] pub fn note_direct_view_activation(&self, direct_view_active: &AtomicBool) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.mode.is_active() {
            direct_view_active.store(true, Ordering::Release);
        }
    }

    /// Atomically checks `AppAxMode` under the registry lock, clears `direct_view_active`,
    /// and enqueues `Inbox::deactivate` before releasing the lock (calling `wake()` outside all
    /// locks). Pairing the enqueue with `apply_event` under the same registry lock prevents a
    /// concurrent `AXManualAccessibility` / `AXEnhancedUserInterface` activation from being
    /// overwritten by a stale deactivation.
    #[doc(hidden)] pub fn try_expire_direct_view(
        &self,
        direct_view_active: &AtomicBool,
        shared: &Shared,
    ) -> DirectViewExpireResult {
        let result = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.mode.is_active() {
                direct_view_active.store(false, Ordering::Release);
                DirectViewExpireResult::OwnedByAppAx
            } else if direct_view_active.swap(false, Ordering::AcqRel) {
                shared.enqueue(Inbox::deactivate);
                DirectViewExpireResult::Expired
            } else {
                DirectViewExpireResult::NotPinned
            }
        };
        if result == DirectViewExpireResult::Expired {
            shared.wake();
        }
        result
    }

    /// Applies an `NSApplication` attribute update and notifies affected windows outside the lock.
    #[doc(hidden)] pub fn set_attr(&self, attr: AppAxAttr, enabled: bool, workspace_at_active: bool) {
        self.apply_event(AppAxEvent::SetAttr { attr, enabled, workspace_at_active });
    }

    /// Re-evaluates deferred deactivation and wakes registered windows when VoiceOver toggles
    /// after `NSWorkspace` accessibility options or KVO state change.
    #[doc(hidden)] pub fn workspace_changed(&self, workspace_at_active: bool, voiceover_active: bool) {
        self.apply_event(AppAxEvent::WorkspaceChanged { workspace_at_active, voiceover_active });
    }

    /// Current boolean value of `attr`.
    #[doc(hidden)] pub fn attr_value(&self, attr: AppAxAttr) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.mode.value(attr)
    }

    /// Whether app-level accessibility is currently active.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(feature = "accessibility", target_os = "macos"))), allow(dead_code))]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.mode.is_active()
    }

    /// Whether the registry last observed macOS VoiceOver active (`NSWorkspace.isVoiceOverEnabled`).
    /// `AXManualAccessibility`, `AXEnhancedUserInterface`, and Switch Control alone return `false`.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn screen_reader_active(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.voiceover_active
    }

    /// Current live registered window count (for tests).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn registered_count(&self) -> usize {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.windows.retain(|entry| entry.shared.strong_count() > 0);
        inner.windows.len()
    }

    fn apply_event(&self, event: AppAxEvent) {
        let targets: Vec<Arc<Shared>> = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let prev_sr = inner.voiceover_active;
            if let AppAxEvent::WorkspaceChanged { voiceover_active, .. } = event {
                inner.voiceover_active = voiceover_active;
            }
            let effect = step(&mut inner.mode, event);
            let sr_changed = inner.voiceover_active != prev_sr;
            inner.windows.retain(|entry| entry.shared.strong_count() > 0);
            if effect.is_none() && !sr_changed {
                return;
            }
            let mut wake_targets: Vec<Arc<Shared>> = Vec::new();
            match effect {
                Some(AppAxEffect::ActivateUnpinned) => {
                    for entry in &inner.windows {
                        let Some(shared) = entry.shared.upgrade() else { continue };
                        if !entry.direct_view_active.load(Ordering::Acquire) {
                            shared.enqueue(Inbox::activate);
                            wake_targets.push(shared);
                        } else if sr_changed {
                            wake_targets.push(shared);
                        }
                    }
                }
                Some(AppAxEffect::DeactivateUnpinned) => {
                    for entry in &inner.windows {
                        let Some(shared) = entry.shared.upgrade() else { continue };
                        if !entry.direct_view_active.load(Ordering::Acquire) {
                            shared.enqueue(Inbox::deactivate);
                            wake_targets.push(shared);
                        } else if sr_changed {
                            wake_targets.push(shared);
                        }
                    }
                }
                None => {
                    // `voiceover_active` toggled without changing app-level AX activation
                    // (e.g. while `mode` stayed `Lazy`, `Active { enhanced: true, .. }`, or
                    // `HeldByWorkspaceAt` under Switch Control): wake registered windows so
                    // `Host::a11y_receive` refreshes `system_screen_reader` and arms/disarms
                    // covered refresh.
                    for entry in &inner.windows {
                        if let Some(shared) = entry.shared.upgrade() {
                            wake_targets.push(shared);
                        }
                    }
                }
            }
            wake_targets
        };
        for shared in targets {
            shared.wake();
        }
    }
}

/// Evaluates `lease` at `now` and, when due, probes `workspace_at_active`,
/// `last_ax_query_elapsed`, and `registration`'s `AppAxMode`. Checking `workspace_at_active`
/// before `last_ax_query_elapsed` guarantees active VoiceOver / Switch Control clients disarm
/// to [`DirectViewLease::HeldByWorkspaceAt`] with zero background timer wakes even while queries
/// arrive continuously. When expired in `AppAxMode::Lazy` with no active workspace AT and
/// `>= 30 s` elapsed since the most recent AX query, atomically clears `direct_view_active`,
/// enqueues `Inbox::deactivate` under the registry lock (waking outside it), and disarms `lease`.
#[doc(hidden)] pub fn poll_direct_view_lease(
    lease: &mut DirectViewLease,
    registration: &WindowRegistration,
    direct_view_active: &AtomicBool,
    shared: &Arc<Shared>,
    now: Instant,
    last_ax_query_elapsed: impl FnOnce() -> Option<Duration>,
    workspace_at_active: impl FnOnce() -> bool,
) -> LeaseTickOutcome {
    let mut should_check = false;
    for DirectViewEffect::CheckLease in step_direct_view_lease(lease, DirectViewEvent::Turn { now })
    {
        should_check = true;
    }
    if !should_check {
        return LeaseTickOutcome::NotDue;
    }
    if !direct_view_active.load(Ordering::Acquire) {
        let _ = step_direct_view_lease(lease, DirectViewEvent::Disarmed);
        return LeaseTickOutcome::NotDue;
    }
    if workspace_at_active() {
        let _ = step_direct_view_lease(lease, DirectViewEvent::DeferredByWorkspaceAt { now });
        return LeaseTickOutcome::KeptActive;
    }
    if let Some(elapsed) = last_ax_query_elapsed()
        && elapsed < IDLE_DEACTIVATE_DURATION
    {
        let _ = step_direct_view_lease(lease, DirectViewEvent::Renewed { now, elapsed });
        return LeaseTickOutcome::KeptActive;
    }
    match registration.try_expire_direct_view(direct_view_active, shared) {
        DirectViewExpireResult::Expired => {
            let _ = step_direct_view_lease(lease, DirectViewEvent::Disarmed);
            LeaseTickOutcome::Deactivated
        }
        DirectViewExpireResult::OwnedByAppAx => {
            let _ = step_direct_view_lease(lease, DirectViewEvent::Disarmed);
            LeaseTickOutcome::KeptActive
        }
        DirectViewExpireResult::NotPinned => {
            let _ = step_direct_view_lease(lease, DirectViewEvent::Disarmed);
            LeaseTickOutcome::NotDue
        }
    }
}
