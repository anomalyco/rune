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
    /// `NSApplicationDidChangeScreenParametersNotification` or per-window
    /// `NSWindowDidChangeScreenNotification`.
    Reconfigured,
    /// `NSWorkspaceActiveSpaceDidChangeNotification`.
    SpaceChanged,
}

/// Lock-free signal bridging macOS notification observer blocks to `DisplayLink` on the main
/// thread. Marks the link stale across display sleep/wake and screen-parameter changes, and
/// coalesces main-thread `DisplayTick` wakes while the hardware link is running (`Active` or
/// `Coasting`).
#[derive(Debug, Default)]
pub(crate) struct WakeSignal {
    stale: AtomicBool,
    hw_running: AtomicBool,
    active: AtomicBool,
    wake_queued: AtomicBool,
}

impl WakeSignal {
    /// Updates whether the underlying display link is running (`Active` or `Coasting`).
    /// Stopping the hardware link (`false`) also clears active pacing.
    pub(crate) fn set_hw_running(&self, running: bool) {
        if !running {
            self.active.store(false, Ordering::SeqCst);
        }
        self.hw_running.store(running, Ordering::SeqCst);
    }

    /// Updates whether the display link is actively pacing frames (`LinkState::Active`), as
    /// opposed to idle `Coasting` or `Stopped`.
    pub(crate) fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::SeqCst);
    }

    /// Records a notification. Returns `true` when the observer should emit one `DisplayTick`
    /// wake to rebuild immediately without waiting for user input:
    /// - `Sleep` only latches `stale` (zero wakes).
    /// - `Wake` / `Reconfigured` wake while the hardware link is running (`Active` or `Coasting`).
    /// - `SpaceChanged` wakes ONLY while actively pacing (`hw_running && active`), never while
    ///   stopped or coasting idle.
    pub(crate) fn record_notice(&self, notice: DisplayNotice) -> bool {
        self.stale.store(true, Ordering::SeqCst);
        let should_wake = match notice {
            DisplayNotice::Sleep => false,
            DisplayNotice::Wake | DisplayNotice::Reconfigured => {
                self.hw_running.load(Ordering::SeqCst)
            }
            DisplayNotice::SpaceChanged => {
                self.hw_running.load(Ordering::SeqCst) && self.active.load(Ordering::SeqCst)
            }
        };
        should_wake && !self.wake_queued.swap(true, Ordering::SeqCst)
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
        pub(crate) fn new(
            window: &winit::window::Window,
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
            let ns_win = crate::platform::macos::ns_window(window);
            let window_obj: Option<&AnyObject> = ns_win.as_deref().map(|w| {
                let obj: &AnyObject = w;
                obj
            });
            Self::from_centers(workspace_center, default_center, window_obj, signal, wake)
        }

        pub(crate) fn from_centers(
            workspace_center: Option<Retained<AnyObject>>,
            default_center: Option<Retained<AnyObject>>,
            window_obj: Option<&AnyObject>,
            signal: Arc<WakeSignal>,
            wake: crate::runtime::Waker,
        ) -> Option<Self> {
            let mut workspace_tokens =
                Vec::with_capacity(if workspace_center.is_some() { 5 } else { 0 });
            if let Some(center) = &workspace_center {
                for (name, notice) in [
                    ("NSWorkspaceScreensDidSleepNotification", DisplayNotice::Sleep),
                    ("NSWorkspaceWillSleepNotification", DisplayNotice::Sleep),
                    ("NSWorkspaceScreensDidWakeNotification", DisplayNotice::Wake),
                    ("NSWorkspaceDidWakeNotification", DisplayNotice::Wake),
                    ("NSWorkspaceActiveSpaceDidChangeNotification", DisplayNotice::SpaceChanged),
                ] {
                    let signal = Arc::clone(&signal);
                    let wake = Arc::clone(&wake);
                    if let Some(token) = add_observer(center, name, None, move || {
                        if signal.record_notice(notice) {
                            wake();
                        }
                    }) {
                        workspace_tokens.push(token);
                    }
                }
            }
            let mut default_tokens = Vec::with_capacity(if default_center.is_some() {
                1 + usize::from(window_obj.is_some())
            } else {
                0
            });
            if let Some(center) = &default_center {
                let signal_params = Arc::clone(&signal);
                let wake_params = Arc::clone(&wake);
                if let Some(token) = add_observer(
                    center,
                    "NSApplicationDidChangeScreenParametersNotification",
                    None,
                    move || {
                        if signal_params.record_notice(DisplayNotice::Reconfigured) {
                            wake_params();
                        }
                    },
                ) {
                    default_tokens.push(token);
                }
                if let Some(window_obj) = window_obj {
                    let signal_win = Arc::clone(&signal);
                    let wake_win = Arc::clone(&wake);
                    if let Some(token) = add_observer(
                        center,
                        "NSWindowDidChangeScreenNotification",
                        Some(window_obj),
                        move || {
                            if signal_win.record_notice(DisplayNotice::Reconfigured) {
                                wake_win();
                            }
                        },
                    ) {
                        default_tokens.push(token);
                    }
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
        object: Option<&AnyObject>,
        handler: impl Fn() + 'static,
    ) -> Option<Retained<AnyObject>> {
        let block = block2::RcBlock::new(move |_: *mut AnyObject| {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&handler)).is_err() {
                eprintln!("rune: display link notification callback panicked");
            }
        });
        let ns_name = NSString::from_str(name);
        let object_ptr: *const AnyObject = object.map_or(std::ptr::null(), std::ptr::from_ref);
        // SAFETY: `center` is a live `NSNotificationCenter` and `object_ptr` is either null or a
        // live Objective-C object valid for the registration call;
        // `addObserverForName:object:queue:usingBlock:` copies `block` and returns a retained opaque
        // observer token removed in `DisplayWakeObserver::drop`.
        unsafe {
            msg_send![
                center,
                addObserverForName: &*ns_name,
                object: object_ptr,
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

#[cfg(test)]
mod space_change_tests {
    use super::{DisplayNotice, WakeSignal};

    #[test]
    fn space_changed_notice_latches_stale_with_zero_idle_wakes_and_coalesces_active_wakes() {
        let sig = WakeSignal::default();

        // Stopped/idle link: Space transition latches stale with zero wakes.
        assert!(!sig.record_notice(DisplayNotice::SpaceChanged));
        assert!(sig.take_stale());
        assert!(!sig.take_stale());

        // Coasting idle CVDisplayLink (hw_running == true, active == false): Space transition
        // latches stale with ZERO idle wakes.
        sig.set_hw_running(true);
        assert!(!sig.record_notice(DisplayNotice::SpaceChanged));
        assert!(sig.take_stale());
        assert!(!sig.take_stale());

        // Actively pacing link (hw_running && active): coalesces into one wake and latches stale.
        sig.set_active(true);
        assert!(sig.record_notice(DisplayNotice::SpaceChanged));
        assert!(!sig.record_notice(DisplayNotice::SpaceChanged));
        assert!(!sig.record_notice(DisplayNotice::Reconfigured));
        assert!(sig.take_stale());
        assert!(!sig.take_stale());

        // Dropping back to coasting (active == false) suppresses SpaceChanged wakes again.
        sig.set_active(false);
        assert!(!sig.record_notice(DisplayNotice::SpaceChanged));
        assert!(sig.take_stale());

        // Stopping hardware also clears active so restarting hw without active stays silent.
        sig.set_active(true);
        sig.set_hw_running(false);
        assert!(!sig.record_notice(DisplayNotice::SpaceChanged));
        assert!(sig.take_stale());
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[allow(unsafe_code)]
    fn macos_active_space_did_change_notification_latches_stale_with_zero_idle_wakes() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use objc2::msg_send;
        use objc2::rc::Retained;
        use objc2::runtime::{AnyClass, AnyObject};
        use objc2_foundation::NSString;

        let center_cls = AnyClass::get(c"NSNotificationCenter").expect("NSNotificationCenter class");
        // SAFETY: `NSNotificationCenter` is a Foundation class whose `+new` returns a retained instance.
        let workspace: Retained<AnyObject> = unsafe { msg_send![center_cls, new] };
        let signal = Arc::new(WakeSignal::default());
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);

        let observer = super::DisplayWakeObserver::from_centers(
            Some(workspace.clone()),
            None,
            None,
            Arc::clone(&signal),
            Arc::new(move || {
                wakes_cb.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .expect("register DisplayWakeObserver on test workspace notification center");

        let post_space_change = || {
            let ns_name = NSString::from_str("NSWorkspaceActiveSpaceDidChangeNotification");
            // SAFETY: `workspace` is a live local `NSNotificationCenter` owned by this test.
            unsafe {
                let _: () = msg_send![
                    &*workspace,
                    postNotificationName: &*ns_name,
                    object: std::ptr::null::<AnyObject>()
                ];
            }
        };

        // Idle/stopped link: active-Space change latches stale with 0 wakes.
        post_space_change();
        assert_eq!(wakes.load(Ordering::SeqCst), 0);
        assert!(signal.take_stale());
        assert!(!signal.take_stale());

        // Coasting idle CVDisplayLink (hw_running && !active): still 0 idle wakes.
        signal.set_hw_running(true);
        post_space_change();
        assert_eq!(wakes.load(Ordering::SeqCst), 0);
        assert!(signal.take_stale());
        assert!(!signal.take_stale());

        // Active link: burst of Space transitions emits 1 coalesced wake and latches stale.
        signal.set_active(true);
        post_space_change();
        post_space_change();
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert!(signal.take_stale());
        assert!(!signal.take_stale());

        // Dropping observer removes the Space-change token cleanly.
        drop(observer);
        post_space_change();
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert!(!signal.take_stale());
    }
}
