//! Pure macOS `DisplayLink` native attachment lifecycle, sleep/wake notification signal, and
//! failed-`start()` retry cooldown policy.
//!
//! Kept free of CoreVideo and Objective-C so every sleep/wake recovery, failed-`start()` retry,
//! and `Drop` detach transition runs headless on every host with a deterministic clock.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::machine::Effects;
use crate::time::Instant;

/// How long after a failed creation or `CVDisplayLinkStart` `DisplayLink::retry` waits before
/// attempting to allocate a fresh `CVDisplayLink`.
pub(crate) const RETRY_COOLDOWN: Duration = Duration::from_secs(1);

/// Ownership and liveness state of a `DisplayLink`'s native `CVDisplayLink` handle, paired
/// output callback pointer, and `PromotionHint` `CADisplayLink`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AttachmentState {
    /// A `CVDisplayLink` is retained with `tick` attached as its output callback.
    Attached,
    /// The prior `CVDisplayLink` has been unconditionally stopped, callback-detached, and dropped
    /// while a fresh `CVDisplayLink` is being created for a display wake or reconfiguration.
    Rebuilding,
    /// `CVDisplayLinkStart` or link recreation returned a non-zero CoreVideo `status`.
    /// Any prior `CVDisplayLink` has already been stopped, callback-detached, and released, and
    /// `PromotionHint` has been invalidated so callers can clear `Option<DisplayLink>` to `None`
    /// and let `DisplayLink::retry` recreate it.
    Broken { status: i32 },
    /// Explicitly detached for teardown (`Drop`). Every subsequent event is a strict no-op so
    /// repeated detach calls are idempotent.
    #[default]
    Detached,
}

impl AttachmentState {
    /// Whether this handle currently owns a live `CVDisplayLink` eligible to start or tick.
    pub(crate) fn is_attached(self) -> bool {
        matches!(self, Self::Attached)
    }

    /// Whether a non-zero CoreVideo status broke this handle and callers should clear their
    /// `Option<DisplayLink>` slot to `None` for `DisplayLink::retry`.
    pub(crate) fn is_broken(self) -> bool {
        matches!(self, Self::Broken { .. })
    }

    /// CoreVideo status that broke this handle, when in [`Self::Broken`].
    pub(crate) fn failure_status(self) -> Option<i32> {
        match self {
            Self::Broken { status } => Some(status),
            Self::Attached | Self::Rebuilding | Self::Detached => None,
        }
    }
}

/// Lifecycle inputs to [`step_attachment`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttachmentEvent {
    /// Unconditional rebuild triggered by `WindowEvent::Occluded(false)`, uncover/unhide, a
    /// macOS display/system wake notification, or a screen-parameter reconfiguration — even when
    /// `CGDirectDisplayID` and `NSView*` are unchanged.
    Rebuild { was_active: bool },
    /// Fresh `CVDisplayLink` was created and its output callback was attached.
    Rebuilt { restart: bool },
    /// `CVDisplayLinkStart` or link recreation returned a non-zero CoreVideo `status`.
    Failed { status: i32 },
    /// Unconditional teardown (`Drop`): stops `CVDisplayLink` even when `DisplayLinkCore` is
    /// already `Stopped`, clears the output callback `(None, null_mut())`, releases the link,
    /// and invalidates `PromotionHint`.
    Detach,
}

/// Imperative CoreVideo / QuartzCore actions emitted by [`step_attachment`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttachmentEffect {
    /// Unconditionally call `CVDisplayLinkStop`, `CVDisplayLinkSetOutputCallback(None, null_mut())`,
    /// drop `CFRetained<CVDisplayLink>`, reset `Callback` atomics, and invalidate
    /// `PromotionHint`'s `CADisplayLink`.
    StopAndDetachLink,
    /// Reset `DisplayLinkCore` back to `Stopped`, clearing urgent admission and display drain.
    ResetCore,
    /// Create a fresh `CVDisplayLink`, attach `tick`, clear cached `CGDirectDisplayID` so
    /// `set_current_cg_display` always runs, and re-bind `PromotionHint`.
    CreateLink { restart: bool },
    /// Clear `LAST_FAILURE` after a successful rebuild.
    ClearFailure,
    /// Restart the freshly rebuilt link because it was actively driving redraws before rebuild.
    RestartLink,
    /// Record non-zero `status` in `LAST_FAILURE` so `pacing()` reports `Pacing::Failed(status)`
    /// and `DisplayLink::retry` enforces [`RETRY_COOLDOWN`].
    RecordFailure { status: i32 },
}

/// Pure transition for [`AttachmentState`].
pub(crate) fn step_attachment(
    state: &mut AttachmentState,
    event: AttachmentEvent,
) -> Effects<AttachmentEffect> {
    match (*state, event) {
        (AttachmentState::Detached, _) => Effects::none(),
        (AttachmentState::Rebuilding, AttachmentEvent::Rebuild { .. }) => Effects::none(),
        (AttachmentState::Attached, AttachmentEvent::Rebuild { was_active }) => {
            *state = AttachmentState::Rebuilding;
            let mut fx = Effects::two(
                AttachmentEffect::StopAndDetachLink,
                AttachmentEffect::ResetCore,
            );
            fx.push(AttachmentEffect::CreateLink { restart: was_active });
            fx
        }
        (AttachmentState::Broken { .. }, AttachmentEvent::Rebuild { was_active }) => {
            *state = AttachmentState::Rebuilding;
            Effects::two(
                AttachmentEffect::ResetCore,
                AttachmentEffect::CreateLink { restart: was_active },
            )
        }
        (AttachmentState::Rebuilding, AttachmentEvent::Rebuilt { restart }) => {
            *state = AttachmentState::Attached;
            if restart {
                Effects::two(AttachmentEffect::ClearFailure, AttachmentEffect::RestartLink)
            } else {
                Effects::one(AttachmentEffect::ClearFailure)
            }
        }
        (
            AttachmentState::Attached | AttachmentState::Broken { .. },
            AttachmentEvent::Rebuilt { .. },
        ) => Effects::none(),
        (AttachmentState::Attached, AttachmentEvent::Failed { status }) => {
            *state = AttachmentState::Broken { status };
            let mut fx = Effects::two(
                AttachmentEffect::StopAndDetachLink,
                AttachmentEffect::ResetCore,
            );
            fx.push(AttachmentEffect::RecordFailure { status });
            fx
        }
        (AttachmentState::Rebuilding, AttachmentEvent::Failed { status }) => {
            *state = AttachmentState::Broken { status };
            Effects::one(AttachmentEffect::RecordFailure { status })
        }
        (AttachmentState::Broken { .. }, AttachmentEvent::Failed { status }) => {
            *state = AttachmentState::Broken { status };
            Effects::one(AttachmentEffect::RecordFailure { status })
        }
        (AttachmentState::Attached, AttachmentEvent::Detach) => {
            *state = AttachmentState::Detached;
            Effects::one(AttachmentEffect::StopAndDetachLink)
        }
        (AttachmentState::Rebuilding | AttachmentState::Broken { .. }, AttachmentEvent::Detach) => {
            *state = AttachmentState::Detached;
            Effects::none()
        }
    }
}

/// Category of macOS display/system lifecycle notification observed by `DisplayLink`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisplayNotice {
    /// `NSWorkspaceScreensDidSleepNotification` or `NSWorkspaceWillSleepNotification`.
    Sleep,
    /// `NSWorkspaceScreensDidWakeNotification` or `NSWorkspaceDidWakeNotification`.
    Wake,
    /// `NSApplicationDidChangeScreenParametersNotification`.
    Reconfigured,
}

/// Lock-free signal bridging macOS notification observer blocks to `DisplayLink` on the main
/// thread. Marks the link stale across display sleep/wake and screen-parameter changes, and
/// coalesces main-thread `DisplayTick` wakes while the hardware link is running (`Active` or
/// `Coasting`).
#[derive(Debug, Default)]
pub(crate) struct WakeSignal {
    stale: AtomicBool,
    hw_running: AtomicBool,
    wake_queued: AtomicBool,
}

impl WakeSignal {
    /// Updates whether the underlying `CVDisplayLink` is running (`Active` or `Coasting`).
    pub(crate) fn set_hw_running(&self, running: bool) {
        self.hw_running.store(running, Ordering::SeqCst);
    }

    /// Records a notification. Returns `true` when the observer should emit one `DisplayTick`
    /// wake to rebuild a currently running link immediately without waiting for user input.
    /// Sleep notifications and notices on already-stopped links only latch `stale` (zero wakes).
    pub(crate) fn record_notice(&self, notice: DisplayNotice) -> bool {
        self.stale.store(true, Ordering::SeqCst);
        matches!(notice, DisplayNotice::Wake | DisplayNotice::Reconfigured)
            && self.hw_running.load(Ordering::SeqCst)
            && !self.wake_queued.swap(true, Ordering::SeqCst)
    }

    /// Consumes a pending stale mark with zero atomic RMWs on the steady-state hot path.
    /// Clears `wake_queued` before swapping `stale` so a concurrent notification arriving right
    /// after this returns `false` is guaranteed to queue a fresh wake while `hw_running` is true.
    pub(crate) fn take_stale(&self) -> bool {
        if !self.stale.load(Ordering::Acquire) && !self.wake_queued.load(Ordering::Acquire) {
            return false;
        }
        self.wake_queued.store(false, Ordering::SeqCst);
        self.stale.swap(false, Ordering::SeqCst)
    }
}

/// Whether `DisplayLink::retry` may attempt to create a new `CVDisplayLink` at `now`.
pub(crate) fn retry_due(last_failure: Option<(i32, Instant)>, now: Instant) -> bool {
    last_failure.is_none_or(|(_, at)| now.saturating_duration_since(at) >= RETRY_COOLDOWN)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod native {
    use std::sync::Arc;

    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{MainThreadMarker, msg_send};
    use objc2_foundation::NSString;

    use super::{DisplayNotice, WakeSignal};

    /// Observes macOS display/system sleep, wake, and screen-parameter reconfiguration
    /// notifications so stale `CVDisplayLink` / `CADisplayLink` handles rebuild even when
    /// `CGDirectDisplayID` and `NSView*` stay unchanged and no `WindowEvent::Occluded` arrives.
    /// Every observer token is removed in `Drop`.
    pub(crate) struct DisplayWakeObserver {
        workspace_center: Option<Retained<AnyObject>>,
        workspace_tokens: Vec<Retained<AnyObject>>,
        default_center: Option<Retained<AnyObject>>,
        default_tokens: Vec<Retained<AnyObject>>,
    }

    impl DisplayWakeObserver {
        pub(crate) fn new_for_window(
            window: &winit::window::Window,
            signal: Arc<WakeSignal>,
            wake: crate::runtime::Waker,
        ) -> Option<Self> {
            let ns_win = crate::platform::macos::ns_window(window);
            let win_ptr = ns_win
                .as_ref()
                .map_or(std::ptr::null(), |w| Retained::as_ptr(w).cast::<AnyObject>());
            Self::new_with_window(win_ptr, signal, wake)
        }

        fn new_with_window(
            window_ptr: *const AnyObject,
            signal: Arc<WakeSignal>,
            wake: crate::runtime::Waker,
        ) -> Option<Self> {
            let _mtm = MainThreadMarker::new()?;
            let workspace_center: Option<Retained<AnyObject>> =
                AnyClass::get(c"NSWorkspace").and_then(|cls| {
                    // SAFETY: called on the main thread; `NSWorkspace.sharedWorkspace` and its
                    // `notificationCenter` are AppKit singletons for the process lifetime.
                    unsafe {
                        let workspace: *mut AnyObject = msg_send![cls, sharedWorkspace];
                        if workspace.is_null() {
                            return None;
                        }
                        msg_send![workspace, notificationCenter]
                    }
                });
            let default_center: Option<Retained<AnyObject>> =
                AnyClass::get(c"NSNotificationCenter").and_then(|cls| {
                    // SAFETY: `+[NSNotificationCenter defaultCenter]` is a Foundation singleton.
                    unsafe { msg_send![cls, defaultCenter] }
                });
            let mut obs = Self::from_centers(
                workspace_center,
                default_center.clone(),
                Arc::clone(&signal),
                Arc::clone(&wake),
            );
            if let Some(center) = default_center
                && !window_ptr.is_null()
                && let Some(token) = add_observer_for(
                    &center,
                    "NSWindowDidChangeScreenNotification",
                    window_ptr,
                    move || {
                        if signal.record_notice(DisplayNotice::Reconfigured) {
                            wake();
                        }
                    },
                )
            {
                if let Some(existing) = &mut obs {
                    existing.default_tokens.push(token);
                } else {
                    obs = Some(Self {
                        workspace_center: None,
                        workspace_tokens: Vec::new(),
                        default_center: Some(center),
                        default_tokens: vec![token],
                    });
                }
            }
            obs
        }

        pub(crate) fn from_centers(
            workspace_center: Option<Retained<AnyObject>>,
            default_center: Option<Retained<AnyObject>>,
            signal: Arc<WakeSignal>,
            wake: crate::runtime::Waker,
        ) -> Option<Self> {
            let mut workspace_tokens = Vec::with_capacity(if workspace_center.is_some() { 4 } else { 0 });
            if let Some(center) = &workspace_center {
                for (name, notice) in [
                    ("NSWorkspaceScreensDidSleepNotification", DisplayNotice::Sleep),
                    ("NSWorkspaceWillSleepNotification", DisplayNotice::Sleep),
                    ("NSWorkspaceScreensDidWakeNotification", DisplayNotice::Wake),
                    ("NSWorkspaceDidWakeNotification", DisplayNotice::Wake),
                ] {
                    let signal = Arc::clone(&signal);
                    let wake = Arc::clone(&wake);
                    if let Some(token) = add_observer(center, name, move || {
                        if signal.record_notice(notice) {
                            wake();
                        }
                    }) {
                        workspace_tokens.push(token);
                    }
                }
            }
            let mut default_tokens = Vec::with_capacity(usize::from(default_center.is_some()));
            if let Some(center) = &default_center {
                let signal = Arc::clone(&signal);
                let wake = Arc::clone(&wake);
                if let Some(token) = add_observer(
                    center,
                    "NSApplicationDidChangeScreenParametersNotification",
                    move || {
                        if signal.record_notice(DisplayNotice::Reconfigured) {
                            wake();
                        }
                    },
                ) {
                    default_tokens.push(token);
                }
            }
            if workspace_tokens.is_empty() && default_tokens.is_empty() {
                return None;
            }
            Some(Self { workspace_center, workspace_tokens, default_center, default_tokens })
        }
    }

    impl Drop for DisplayWakeObserver {
        fn drop(&mut self) {
            if let Some(center) = &self.workspace_center {
                for token in self.workspace_tokens.drain(..) {
                    // SAFETY: `token` was returned by `center`'s `addObserverForName:object:queue:usingBlock:`.
                    unsafe {
                        let _: () = msg_send![&**center, removeObserver: &*token];
                    }
                }
            }
            if let Some(center) = &self.default_center {
                for token in self.default_tokens.drain(..) {
                    // SAFETY: `token` was returned by `center`'s `addObserverForName:object:queue:usingBlock:`.
                    unsafe {
                        let _: () = msg_send![&**center, removeObserver: &*token];
                    }
                }
            }
        }
    }

    fn add_observer(
        center: &AnyObject,
        name: &str,
        handler: impl Fn() + 'static,
    ) -> Option<Retained<AnyObject>> {
        add_observer_for(center, name, std::ptr::null(), handler)
    }

    fn add_observer_for(
        center: &AnyObject,
        name: &str,
        object: *const AnyObject,
        handler: impl Fn() + 'static,
    ) -> Option<Retained<AnyObject>> {
        let block = block2::RcBlock::new(move |_: *mut AnyObject| {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&handler)).is_err() {
                eprintln!("rune: display link notification callback panicked");
            }
        });
        let ns_name = NSString::from_str(name);
        // SAFETY: `center` is a live `NSNotificationCenter`, and `object` is either null or a
        // live `NSWindow` whose observer token is removed in `DisplayWakeObserver::drop`.
        unsafe {
            msg_send![
                center,
                addObserverForName: &*ns_name,
                object: object,
                queue: std::ptr::null::<AnyObject>(),
                usingBlock: &*block
            ]
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) use native::DisplayWakeObserver;

#[cfg(test)]
#[path = "display_link_recovery_tests.rs"]
mod tests;
