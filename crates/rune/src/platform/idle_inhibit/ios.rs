//! iOS display idle-inhibit backend using `UIApplication.sharedApplication.idleTimerDisabled`.
//!
//! `UIApplication.idleTimerDisabled` is a single process-wide, main-thread-only boolean shared
//! with the host app (when `RuneView` is embedded in UIKit or SwiftUI). This module combines:
//! - [`SharedIdleTimer`]: process-wide reference counting via [`RefCountState`] that captures the
//!   host app's `isIdleTimerDisabled` baseline on `0 -> 1`, sets `idleTimerDisabled = true`, and
//!   restores the exact captured baseline on `1 -> 0` so releasing Rune's hold never clears a hold
//!   the host app already engaged.
//! - [`Controller`] (wrapped on iOS as `IosIdleInhibit`): per-`RuneView` controller driven by
//!   [`State`] that only holds a reference while the view is visible, active, and requesting
//!   keep-awake, releasing cleanly on disable, resign-active, background, detach, termination, or
//!   drop.
//!
//! Compiled on iOS and on every host test target so multi-view refcounting, baseline restoration,
//! lifecycle suspend/resume, idempotency, soft failure rollback, and drop release are verified
//! off-device.

use super::machine::{
    Effect, Event, RefCountEffect, RefCountEvent, RefCountState, State, step, step_refcount,
};

/// Low-level reader/writer for `UIApplication.sharedApplication.idleTimerDisabled`.
pub(crate) trait IdleTimerBackend {
    /// Reads the current `isIdleTimerDisabled` value.
    fn is_idle_timer_disabled(&mut self) -> Result<bool, &'static str>;
    /// Updates `idleTimerDisabled` to `disabled`.
    fn set_idle_timer_disabled(&mut self, disabled: bool) -> Result<(), &'static str>;
}

/// Process-wide acquire/release operations backing [`Controller`].
///
/// On iOS this routes through the process-wide `SHARED` [`SharedIdleTimer`] guarded on the UIKit
/// main thread. Host tests inject a local `SharedIdleTimer` paired with a fake backend.
pub(crate) trait IdleTimerOps {
    /// Acquires one reference to the shared idle-timer hold.
    fn acquire(&mut self) -> Result<(), &'static str>;
    /// Releases one previously acquired reference to the shared idle-timer hold.
    fn release(&mut self);
}

/// Process-wide reference count and captured host `isIdleTimerDisabled` baseline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SharedIdleTimer {
    refcount: RefCountState,
    baseline: Option<bool>,
}

impl SharedIdleTimer {
    /// Creates an idle shared counter with no captured baseline.
    pub(crate) const fn new() -> Self {
        Self {
            refcount: RefCountState::Idle,
            baseline: None,
        }
    }

    /// Active hold count across all `RuneView` instances.
    #[cfg(test)]
    pub(crate) const fn count(&self) -> usize {
        self.refcount.count()
    }

    /// Captured host `isIdleTimerDisabled` baseline while at least one hold is active.
    #[cfg(test)]
    pub(crate) const fn baseline(&self) -> Option<bool> {
        self.baseline
    }

    /// Acquires one hold, reading the host baseline and enabling `idleTimerDisabled` only on the
    /// `0 -> 1` transition. Rolls back the refcount and leaves `baseline` unset on failure.
    pub(crate) fn acquire<B: IdleTimerBackend>(
        &mut self,
        backend: &mut B,
    ) -> Result<(), &'static str> {
        let mut engage = false;
        for effect in step_refcount(&mut self.refcount, RefCountEvent::Acquire) {
            if effect == RefCountEffect::Engage {
                engage = true;
            }
        }
        if !engage {
            return Ok(());
        }
        match backend.is_idle_timer_disabled() {
            Ok(baseline) => {
                if let Err(err) = backend.set_idle_timer_disabled(true) {
                    let _effects =
                        step_refcount(&mut self.refcount, RefCountEvent::AcquireFailed);
                    self.baseline = None;
                    return Err(err);
                }
                self.baseline = Some(baseline);
                Ok(())
            }
            Err(err) => {
                let _effects = step_refcount(&mut self.refcount, RefCountEvent::AcquireFailed);
                self.baseline = None;
                Err(err)
            }
        }
    }

    /// Releases one hold, restoring the exact captured host baseline only on the `1 -> 0`
    /// transition.
    pub(crate) fn release<B: IdleTimerBackend>(&mut self, backend: &mut B) {
        let mut disengage = false;
        for effect in step_refcount(&mut self.refcount, RefCountEvent::Release) {
            if effect == RefCountEffect::Disengage {
                disengage = true;
            }
        }
        if disengage {
            let baseline = self.baseline.take().unwrap_or(false);
            backend.set_idle_timer_disabled(baseline).ok();
        }
    }
}

/// Per-`RuneView` idle-inhibit controller parameterized by [`IdleTimerOps`] for host testing.
pub(crate) struct Controller<O: IdleTimerOps> {
    state: State,
    visible: bool,
    active: bool,
    holding: bool,
    logged_failure: bool,
    ops: O,
}

impl<O: IdleTimerOps> Controller<O> {
    /// Creates a hidden, active controller matching `ios::machine::State::default()`.
    pub(crate) const fn new(requested: bool, ops: O) -> Self {
        Self {
            state: State::new(requested),
            visible: false,
            active: true,
            holding: false,
            logged_failure: false,
            ops,
        }
    }

    /// Whether keep-awake is currently requested for this view.
    pub(crate) const fn requested(&self) -> bool {
        self.state.requested()
    }

    /// Whether this view currently holds an active reference on the shared idle timer.
    #[cfg(test)]
    pub(crate) const fn is_inhibiting(&self) -> bool {
        self.state.is_inhibiting()
    }

    /// Updates whether keep-awake is requested for this view, acquiring or releasing immediately
    /// when the view is both visible and active.
    pub(crate) fn set_requested(&mut self, requested: bool) {
        self.apply_event(Event::SetRequested(requested));
    }

    /// Updates whether this view is visible on screen with an attached foreground surface.
    pub(crate) fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        self.sync_shown();
    }

    /// Updates whether the view's app/scene is active (`ResignActive` / `BecomeActive`).
    pub(crate) fn set_active(&mut self, active: bool) {
        self.active = active;
        self.sync_shown();
    }

    /// Releases any active hold and marks the view hidden while preserving `requested` for a
    /// future attach/show.
    pub(crate) fn release(&mut self) {
        self.visible = false;
        self.apply_event(Event::Hidden);
    }

    fn sync_shown(&mut self) {
        let event = if self.visible && self.active {
            Event::Shown
        } else {
            Event::Hidden
        };
        self.apply_event(event);
    }

    fn apply_event(&mut self, event: Event) {
        for effect in step(&mut self.state, event) {
            match effect {
                Effect::Acquire => self.acquire(),
                Effect::Release => self.release_hold(),
            }
        }
    }

    fn acquire(&mut self) {
        if self.holding {
            return;
        }
        match self.ops.acquire() {
            Ok(()) => {
                self.holding = true;
            }
            Err(err) => {
                let _effects = step(&mut self.state, Event::AcquireFailed);
                if !self.logged_failure {
                    self.logged_failure = true;
                    eprintln!("rune: keep_awake unavailable: {err}");
                }
            }
        }
    }

    fn release_hold(&mut self) {
        if std::mem::take(&mut self.holding) {
            self.ops.release();
        }
    }
}

impl<O: IdleTimerOps> Drop for Controller<O> {
    fn drop(&mut self) {
        for effect in step(&mut self.state, Event::Drop) {
            if effect == Effect::Release {
                self.release_hold();
            }
        }
    }
}

/// Per-`RuneView` idle-inhibit controller backed by `UIApplication.sharedApplication.idleTimerDisabled`.
#[cfg(target_os = "ios")]
pub(crate) struct IosIdleInhibit(Controller<imp::SystemIdleTimer>);

#[cfg(target_os = "ios")]
impl IosIdleInhibit {
    /// Creates a new controller initialized with `App::keep_awake(requested)`.
    pub(crate) const fn new(requested: bool) -> Self {
        Self(Controller::new(requested, imp::SystemIdleTimer))
    }

    /// Whether keep-awake is currently requested for this view.
    pub(crate) const fn requested(&self) -> bool {
        self.0.requested()
    }

    /// Updates whether keep-awake is requested for this view.
    pub(crate) fn set_requested(&mut self, requested: bool) {
        self.0.set_requested(requested);
    }

    /// Updates whether this view is visible with an attached foreground surface.
    pub(crate) fn set_visible(&mut self, visible: bool) {
        self.0.set_visible(visible);
    }

    /// Updates whether this view's app/scene is active (`ResignActive` / `BecomeActive`).
    pub(crate) fn set_active(&mut self, active: bool) {
        self.0.set_active(active);
    }

    /// Releases any active hold while remembering `requested` for a future attach/show.
    pub(crate) fn release(&mut self) {
        self.0.release();
    }
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod imp {
    use std::sync::Mutex;

    use rune_objc::foundation::NSThread;
    use rune_objc::{
        AnyObject, BOOL, autoreleasepool, from_objc_bool, lookup_class, msg_send, objc_bool,
    };

    use super::{IdleTimerBackend, IdleTimerOps, SharedIdleTimer};

    static SHARED: Mutex<SharedIdleTimer> = Mutex::new(SharedIdleTimer::new());

    fn shared_application() -> Result<*mut AnyObject, &'static str> {
        if !NSThread::is_main_thread() {
            return Err("UIApplication.idleTimerDisabled must be updated on the main thread");
        }
        let Some(app_cls) = lookup_class(c"UIApplication") else {
            return Err("UIApplication unavailable");
        };
        // SAFETY: `+[UIApplication sharedApplication]` returns the process-lifetime singleton (or
        // `nil` in app extensions / before UIKit initialization) on the verified main thread.
        let app: *mut AnyObject = unsafe { msg_send![app_cls, sharedApplication] };
        if app.is_null() {
            return Err("UIApplication.sharedApplication returned nil");
        }
        Ok(app)
    }

    struct UiApplicationBackend;

    impl IdleTimerBackend for UiApplicationBackend {
        fn is_idle_timer_disabled(&mut self) -> Result<bool, &'static str> {
            autoreleasepool(|| {
                let app = shared_application()?;
                // SAFETY: `app` is the live non-null `UIApplication` singleton on the verified
                // main thread; `isIdleTimerDisabled` is a standard `BOOL` getter since iOS 2.0.
                let disabled: BOOL = unsafe { msg_send![app, isIdleTimerDisabled] };
                Ok(from_objc_bool(disabled))
            })
        }

        fn set_idle_timer_disabled(&mut self, disabled: bool) -> Result<(), &'static str> {
            autoreleasepool(|| {
                let app = shared_application()?;
                let raw = objc_bool(disabled);
                // SAFETY: `app` is the live non-null `UIApplication` singleton on the verified
                // main thread; `setIdleTimerDisabled:` is a standard `BOOL` setter since iOS 2.0.
                unsafe {
                    let _: () = msg_send![app, setIdleTimerDisabled: raw];
                }
                Ok(())
            })
        }
    }

    fn release_on_main() {
        let mut shared = crate::sync::lock_unpoisoned(&SHARED);
        shared.release(&mut UiApplicationBackend);
    }

    pub(super) struct SystemIdleTimer;

    impl IdleTimerOps for SystemIdleTimer {
        fn acquire(&mut self) -> Result<(), &'static str> {
            if !NSThread::is_main_thread() {
                return Err("UIApplication.idleTimerDisabled must be updated on the main thread");
            }
            let mut shared = crate::sync::lock_unpoisoned(&SHARED);
            shared.acquire(&mut UiApplicationBackend)
        }

        fn release(&mut self) {
            if NSThread::is_main_thread() {
                release_on_main();
            } else {
                // Keep the refcount and captured baseline intact until the main queue runs so a
                // concurrent main-thread acquire cannot observe a stale baseline or reorder writes.
                crate::platform::main_queue::on_main(release_on_main);
            }
        }
    }
}

#[cfg(test)]
#[path = "ios_tests.rs"]
mod tests;
