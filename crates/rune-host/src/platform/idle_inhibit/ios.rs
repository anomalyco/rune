//! iOS display idle-inhibit backend using `UIApplication.sharedApplication.idleTimerDisabled`.
//!
//! `UIApplication.idleTimerDisabled` is a single process-wide, main-thread-only boolean shared
//! with the host app (when `RuneView` is embedded in UIKit or SwiftUI). This module combines:
//! - [`SharedIdleTimer`]: process-wide reference counting via [`RefCountState`] that captures the
//!   host app's `isIdleTimerDisabled` baseline on `0 -> 1`, sets `idleTimerDisabled = true`, and
//!   restores the exact captured baseline on `1 -> 0` so releasing Rune's hold never clears a hold
//!   the host app already engaged.
//! - [`Controller`] (wrapped on iOS as `IosIdleInhibit`): per-`RuneView` controller driven by
//!   [`State`] that only holds a reference while the view is visible, active, unpaused by the host,
//!   and not app-backgrounded, releasing cleanly on disable, host pause, resign-active, background,
//!   detach, termination, or drop.
//!
//! Compiled on iOS and on every host test target so multi-view refcounting, baseline restoration,
//! lifecycle suspend/resume, idempotency, soft failure rollback, and drop release are verified
//! off-device.

use std::collections::VecDeque;

use super::machine::{
    Effect, Event, RefCountEffect, RefCountEvent, RefCountState, State, step, step_refcount,
};

/// App/scene or explicit host lifecycle transition affecting [`Controller`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LifecycleSignal {
    /// App/scene entered or left the active state (`ResignActive` / `BecomeActive`).
    AppActive(bool),
    /// App/scene entered or left the background (`DidEnterBackground` / `WillEnterForeground`).
    AppBackgrounded(bool),
    /// Host explicitly paused or resumed this view (`rune_ios_view_pause` / `rune_ios_view_resume`).
    HostPaused(bool),
}

impl LifecycleSignal {
    /// Whether this transition can lift a keep-awake suspension and should therefore drain pending
    /// handle updates before re-acquiring.
    #[doc(hidden)] pub const fn may_resume(self) -> bool {
        matches!(
            self,
            Self::AppActive(true) | Self::AppBackgrounded(false) | Self::HostPaused(false)
        )
    }

    /// Classifies an iOS background/foreground event from its dispatch origin (`true` for explicit
    /// host `rune_ios_view_pause` / `rune_ios_view_resume`, `false` for UIKit/scene notifications).
    #[doc(hidden)] pub const fn from_background(backgrounded: bool, from_host: bool) -> Self {
        if from_host {
            Self::HostPaused(backgrounded)
        } else {
            Self::AppBackgrounded(backgrounded)
        }
    }
}

/// Low-level reader/writer for `UIApplication.sharedApplication.idleTimerDisabled`.
#[doc(hidden)] pub trait IdleTimerBackend {
    /// Reads the current `isIdleTimerDisabled` value.
    fn is_idle_timer_disabled(&mut self) -> Result<bool, &'static str>;
    /// Updates `idleTimerDisabled` to `disabled`.
    fn set_idle_timer_disabled(&mut self, disabled: bool) -> Result<(), &'static str>;
}

/// Process-wide acquire/release operations backing [`Controller`].
///
/// On iOS this routes through the process-wide `SHARED` [`SharedIdleTimer`] guarded on the UIKit
/// main thread. Host tests inject a local `SharedIdleTimer` paired with a fake backend.
#[doc(hidden)] pub trait IdleTimerOps {
    /// Acquires one reference to the shared idle-timer hold.
    fn acquire(&mut self) -> Result<(), &'static str>;
    /// Releases one previously acquired reference to the shared idle-timer hold.
    fn release(&mut self);
}

/// Process-wide reference count and captured host `isIdleTimerDisabled` baseline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct SharedIdleTimer {
    #[doc(hidden)] pub refcount: RefCountState,
    #[doc(hidden)] pub baseline: Option<bool>,
}

impl SharedIdleTimer {
    /// Creates an idle shared counter with no captured baseline.
    #[doc(hidden)] pub const fn new() -> Self {
        Self {
            refcount: RefCountState::Idle,
            baseline: None,
        }
    }

    /// Active hold count across all `RuneView` instances.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn count(&self) -> usize {
        self.refcount.count()
    }

    /// Captured host `isIdleTimerDisabled` baseline while at least one hold is active.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn baseline(&self) -> Option<bool> {
        self.baseline
    }

    /// Acquires one hold, reading the host baseline and enabling `idleTimerDisabled` only on the
    /// `0 -> 1` transition. Rolls back the refcount and leaves `baseline` unset on failure.
    #[doc(hidden)] pub fn acquire<B: IdleTimerBackend>(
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
    #[doc(hidden)] pub fn release<B: IdleTimerBackend>(&mut self, backend: &mut B) {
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
#[doc(hidden)] pub struct Controller<O: IdleTimerOps> {
    #[doc(hidden)] pub state: State,
    #[doc(hidden)] pub visible: bool,
    #[doc(hidden)] pub active: bool,
    #[doc(hidden)] pub host_paused: bool,
    #[doc(hidden)] pub app_backgrounded: bool,
    #[doc(hidden)] pub holding: bool,
    #[doc(hidden)] pub logged_failure: bool,
    #[doc(hidden)] pub ops: O,
}

impl<O: IdleTimerOps> Controller<O> {
    /// Creates a hidden, active controller matching `ios::machine::State::default()`.
    #[doc(hidden)] pub const fn new(requested: bool, ops: O) -> Self {
        Self {
            state: State::new(requested),
            visible: false,
            active: true,
            host_paused: false,
            app_backgrounded: false,
            holding: false,
            logged_failure: false,
            ops,
        }
    }

    /// Whether keep-awake is currently requested for this view.
    #[doc(hidden)] pub const fn requested(&self) -> bool {
        self.state.requested()
    }

    /// Whether this view currently holds an active reference on the shared idle timer.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn is_inhibiting(&self) -> bool {
        self.state.is_inhibiting()
    }

    /// Updates whether keep-awake is requested for this view, acquiring or releasing immediately
    /// when the view is visible, active, unpaused, and foregrounded.
    #[doc(hidden)] pub fn set_requested(&mut self, requested: bool) {
        self.apply_event(Event::SetRequested(requested));
    }

    /// Updates whether this view is visible on screen with an attached foreground surface.
    #[doc(hidden)] pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        self.sync_shown();
    }

    /// Updates whether the view's app/scene is active (`ResignActive` / `BecomeActive`).
    ///
    /// Becoming active also clears `app_backgrounded` (matching `ios::machine::step`) without
    /// clearing an explicit `host_paused` hold.
    #[doc(hidden)] pub fn set_active(&mut self, active: bool) {
        self.active = active;
        if active {
            self.app_backgrounded = false;
        }
        self.sync_shown();
    }

    /// Updates whether the host explicitly paused this view (`rune_ios_view_pause` / `resume`).
    #[doc(hidden)] pub fn set_host_paused(&mut self, paused: bool) {
        self.host_paused = paused;
        self.sync_shown();
    }

    /// Updates whether the app/scene is backgrounded (`DidEnterBackground` / `WillEnterForeground`).
    #[doc(hidden)] pub fn set_app_backgrounded(&mut self, backgrounded: bool) {
        self.app_backgrounded = backgrounded;
        self.sync_shown();
    }

    /// Applies a classified app/scene or explicit host lifecycle transition.
    #[doc(hidden)] pub fn apply_lifecycle(&mut self, signal: LifecycleSignal) {
        match signal {
            LifecycleSignal::AppActive(active) => self.set_active(active),
            LifecycleSignal::AppBackgrounded(backgrounded) => {
                self.set_app_backgrounded(backgrounded);
            }
            LifecycleSignal::HostPaused(paused) => self.set_host_paused(paused),
        }
    }

    /// Releases any active hold and marks the view hidden while preserving `requested` for a
    /// future attach/show.
    #[doc(hidden)] pub fn release(&mut self) {
        self.visible = false;
        self.apply_event(Event::Hidden);
    }

    fn sync_shown(&mut self) {
        let event = if self.visible && self.active && !self.host_paused && !self.app_backgrounded {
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

    #[doc(hidden)] pub fn acquire(&mut self) {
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
#[doc(hidden)] pub struct IosIdleInhibit(Controller<imp::SystemIdleTimer>);

#[cfg(target_os = "ios")]
impl IosIdleInhibit {
    /// Creates a new controller initialized with `App::keep_awake(requested)`.
    #[doc(hidden)] pub const fn new(requested: bool) -> Self {
        Self(Controller::new(requested, imp::SystemIdleTimer))
    }

    /// Whether keep-awake is currently requested for this view.
    #[doc(hidden)] pub const fn requested(&self) -> bool {
        self.0.requested()
    }

    /// Updates whether keep-awake is requested for this view.
    #[doc(hidden)] pub fn set_requested(&mut self, requested: bool) {
        self.0.set_requested(requested);
    }

    /// Updates whether this view is visible with an attached foreground surface.
    #[doc(hidden)] pub fn set_visible(&mut self, visible: bool) {
        self.0.set_visible(visible);
    }

    /// Applies a classified app/scene or explicit host lifecycle transition.
    #[doc(hidden)] pub fn apply_lifecycle(&mut self, signal: LifecycleSignal) {
        self.0.apply_lifecycle(signal);
    }

    /// Releases any active hold while remembering `requested` for a future attach/show.
    #[doc(hidden)] pub fn release(&mut self) {
        self.0.release();
    }
}

#[derive(Default)]
#[doc(hidden)] pub struct ViewOriginEntry {
    id: usize,
    #[doc(hidden)] pub step_depth: usize,
    pump_origins: VecDeque<bool>,
    guard_origins: VecDeque<bool>,
}

/// Preserves whether queued `Event::Backgrounded` / `Event::Foregrounded` inputs originated from
/// explicit host pause/resume FFI (`true`) or UIKit/scene notifications (`false`) across
/// `EventPump` deferral and `guard_read` replay, keyed by `ViewCell` address on the main thread.
#[derive(Default)]
#[doc(hidden)] pub struct PauseOriginTracker {
    #[doc(hidden)] pub next_is_host: bool,
    #[doc(hidden)] pub views: Vec<ViewOriginEntry>,
}

impl PauseOriginTracker {
    /// Creates an empty tracker with no pending view entries.
    #[doc(hidden)] pub const fn new() -> Self {
        Self {
            next_is_host: false,
            views: Vec::new(),
        }
    }

    /// Returns whether no view entries or pending host-step marker remain.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        !self.next_is_host && self.views.is_empty()
    }

    /// Marks the immediately following `step_view_retained` call as originating from host FFI.
    #[doc(hidden)] pub fn mark_next_host(&mut self) {
        self.next_is_host = true;
    }

    /// Consumes and returns the marker set by [`Self::mark_next_host`].
    #[doc(hidden)] pub fn take_next_host(&mut self) -> bool {
        std::mem::take(&mut self.next_is_host)
    }

    /// Records the origin of an incoming `Backgrounded` / `Foregrounded` event before entering
    /// `EventPump::dispatch_handled`. Pass `can_borrow_inner` = `cell.inner.try_borrow_mut().is_ok()`
    /// so `EventPump::guard_read` replays reuse the origin captured when the event was deferred.
    #[doc(hidden)] pub fn enqueue(&mut self, id: usize, from_host: bool, can_borrow_inner: bool) {
        let entry = self.entry_mut(id);
        let origin = if entry.step_depth == 0 && !from_host && can_borrow_inner {
            entry.guard_origins.pop_front().unwrap_or(false)
        } else {
            from_host
        };
        entry.pump_origins.push_back(origin);
    }

    /// Records whether `dispatch_handled` ran its closure. When it did not run at `step_depth == 0`,
    /// the event was deferred by `EventPump::guard_read` and will replay via `step_view_retained`.
    #[doc(hidden)] pub fn finish_enqueue(&mut self, id: usize, ran: bool) {
        if ran {
            return;
        }
        if let Some(entry) = self.views.iter_mut().find(|entry| entry.id == id)
            && entry.step_depth == 0
            && let Some(origin) = entry.pump_origins.pop_back()
        {
            entry.guard_origins.push_back(origin);
        }
    }

    /// Pops the FIFO origin for the `Backgrounded` / `Foregrounded` event about to run.
    #[doc(hidden)] pub fn pop_running(&mut self, id: usize) -> bool {
        let origin = self
            .views
            .iter_mut()
            .find(|entry| entry.id == id)
            .and_then(|entry| entry.pump_origins.pop_front())
            .unwrap_or(false);
        self.prune(id);
        origin
    }

    /// Marks entry into a synchronous `dispatch_handled` closure body for `id`.
    #[doc(hidden)] pub fn enter_step(&mut self, id: usize) {
        self.entry_mut(id).step_depth += 1;
    }

    /// Marks exit from a synchronous `dispatch_handled` closure body for `id`.
    #[doc(hidden)] pub fn leave_step(&mut self, id: usize) {
        if let Some(entry) = self.views.iter_mut().find(|entry| entry.id == id) {
            entry.step_depth = entry.step_depth.saturating_sub(1);
        }
        self.prune(id);
    }

    /// Drops all tracked entries for a destroying or deallocating `RuneView`.
    #[doc(hidden)] pub fn clear(&mut self, id: usize) {
        self.views.retain(|entry| entry.id != id);
    }

    fn entry_mut(&mut self, id: usize) -> &mut ViewOriginEntry {
        if let Some(idx) = self.views.iter().position(|entry| entry.id == id) {
            return &mut self.views[idx];
        }
        self.views.push(ViewOriginEntry {
            id,
            ..ViewOriginEntry::default()
        });
        self.views.last_mut().expect("just pushed view origin entry")
    }

    fn prune(&mut self, id: usize) {
        self.views.retain(|entry| {
            entry.id != id
                || entry.step_depth > 0
                || !entry.pump_origins.is_empty()
                || !entry.guard_origins.is_empty()
        });
    }
}

#[cfg(target_os = "ios")]
thread_local! {
    static PAUSE_ORIGINS: std::cell::RefCell<PauseOriginTracker> =
        const { std::cell::RefCell::new(PauseOriginTracker::new()) };
}

/// RAII scope guarding one synchronous `dispatch_handled` step for a `RuneView`.
#[cfg(target_os = "ios")]
#[doc(hidden)] pub struct PauseStepGuard(usize);

#[cfg(target_os = "ios")]
impl Drop for PauseStepGuard {
    fn drop(&mut self) {
        PAUSE_ORIGINS.with(|origins| origins.borrow_mut().leave_step(self.0));
    }
}

/// Marks the immediately following `step_view_retained` call as originating from host FFI.
#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn mark_next_host_step() {
    PAUSE_ORIGINS.with(|origins| origins.borrow_mut().mark_next_host());
}

/// Consumes the host-FFI origin marker set by [`mark_next_host_step`].
#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn take_next_host_step() -> bool {
    PAUSE_ORIGINS.with(|origins| origins.borrow_mut().take_next_host())
}

/// Records the origin of an incoming `Backgrounded` / `Foregrounded` event before `EventPump` runs.
#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn enqueue_pause_origin(view_id: usize, from_host: bool, can_borrow_inner: bool) {
    PAUSE_ORIGINS.with(|origins| {
        origins
            .borrow_mut()
            .enqueue(view_id, from_host, can_borrow_inner);
    });
}

/// Moves an unexecuted `Backgrounded` / `Foregrounded` origin to the `guard_read` replay queue.
#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn finish_pause_enqueue(view_id: usize, ran: bool) {
    PAUSE_ORIGINS.with(|origins| origins.borrow_mut().finish_enqueue(view_id, ran));
}

/// Enters a synchronous `dispatch_handled` step, popping the FIFO origin when `is_bg_fg` is true.
#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn begin_pause_step(view_id: usize, is_bg_fg: bool) -> (PauseStepGuard, bool) {
    PAUSE_ORIGINS.with(|origins| {
        let mut tracker = origins.borrow_mut();
        let from_host = is_bg_fg && tracker.pop_running(view_id);
        tracker.enter_step(view_id);
        (PauseStepGuard(view_id), from_host)
    })
}

/// Clears all tracked pause origins for a destroying or deallocating `RuneView`.
#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn clear_pause_origins(view_id: usize) {
    PAUSE_ORIGINS.with(|origins| origins.borrow_mut().clear(view_id));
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

    #[doc(hidden)] pub struct UiApplicationBackend;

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

    #[doc(hidden)] pub struct SystemIdleTimer;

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
