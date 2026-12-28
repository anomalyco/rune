//! Shared pure-Rust device error scope stack, uncaptured error dispatch, and deferred-on-poll
//! device-loss state shared across direct `dx12`, `vulkan`, and `noop` backends.
//!
//! Error scopes are thread-scoped (matching `wgpu-core` and Rune's native Metal backend) so
//! background pipeline compilation cannot intercept or collide with UI-thread scopes.
//! `destroy()` defers firing the device-lost callback and flipping `is_lost()` until the next
//! `Device::poll()` (preserving `window/gpu_surface_tests.rs` semantics).

#![forbid(unsafe_code)]

use core::fmt;
use core::future::{Ready, ready};
use core::marker::PhantomData;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;

use crate::types::{DeviceLostReason, Error, ErrorFilter, ErrorSource};

/// Callback invoked for device errors not captured by an active [`ErrorScopeGuard`].
#[cfg(not(target_arch = "wasm32"))]
pub trait UncapturedErrorHandler: Fn(Error) + Send + Sync + 'static {}
#[cfg(not(target_arch = "wasm32"))]
impl<F: Fn(Error) + Send + Sync + 'static> UncapturedErrorHandler for F {}

#[cfg(target_arch = "wasm32")]
pub trait UncapturedErrorHandler: Fn(Error) + 'static {}
#[cfg(target_arch = "wasm32")]
impl<F: Fn(Error) + 'static> UncapturedErrorHandler for F {}

#[cfg(not(target_arch = "wasm32"))]
pub type DeviceLostCallback = Box<dyn FnOnce(DeviceLostReason, String) + Send + 'static>;
#[cfg(target_arch = "wasm32")]
pub type DeviceLostCallback = Box<dyn FnOnce(DeviceLostReason, String) + 'static>;

#[derive(Debug)]
struct HubErrorSource(String);

impl fmt::Display for HubErrorSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl core::error::Error for HubErrorSource {}

fn make_error_source(msg: String) -> ErrorSource {
    Box::new(HubErrorSource(msg))
}

#[cold]
#[inline(never)]
fn default_uncaptured_error(err: Error) {
    #[cfg(not(target_arch = "wasm32"))]
    if !std::thread::panicking() {
        panic!("{err}");
    }
    #[cfg(target_arch = "wasm32")]
    let _ = err;
}

struct ScopeEntry {
    id: u64,
    thread: ThreadId,
    filter: ErrorFilter,
    captured: Option<Error>,
}

/// Explicit device-loss lifecycle state machine.
enum LossState {
    /// Device is alive; an optional callback waits for a future loss event.
    Alive {
        callback: Option<DeviceLostCallback>,
    },
    /// `Device::destroy()` was called; `is_lost()` remains `false` and the callback stays armed
    /// until the next `Device::poll()` runs [`ErrorHub::fire_pending_destroy_on_poll`].
    PendingDestroy {
        reason: DeviceLostReason,
        message: String,
        callback: Option<DeviceLostCallback>,
    },
    /// Device loss has been delivered; any late `set_device_lost_callback` fires immediately.
    Lost {
        reason: DeviceLostReason,
        message: String,
    },
}

/// Per-device error scope stack, uncaptured error sink, and device-loss state machine.
pub struct ErrorHub {
    next_scope_id: AtomicU64,
    scopes: Mutex<Vec<ScopeEntry>>,
    uncaptured: Mutex<Option<Arc<dyn UncapturedErrorHandler>>>,
    loss: Mutex<LossState>,
    lost_flag: AtomicBool,
    error_gen: AtomicU64,
}

impl fmt::Debug for ErrorHub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ErrorHub")
            .field("lost", &self.is_lost())
            .field("error_gen", &self.error_gen())
            .finish_non_exhaustive()
    }
}

impl Default for ErrorHub {
    fn default() -> Self {
        Self::new_inner()
    }
}

impl ErrorHub {
    fn new_inner() -> Self {
        Self {
            next_scope_id: AtomicU64::new(1),
            scopes: Mutex::new(Vec::new()),
            uncaptured: Mutex::new(None),
            loss: Mutex::new(LossState::Alive { callback: None }),
            lost_flag: AtomicBool::new(false),
            error_gen: AtomicU64::new(0),
        }
    }

    /// Creates a new shared [`ErrorHub`].
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::new_inner())
    }

    /// Pushes a thread-scoped error filter and returns an [`ErrorScopeGuard`].
    #[must_use]
    pub fn push_error_scope(self: &Arc<Self>, filter: ErrorFilter) -> ErrorScopeGuard {
        let id = self.next_scope_id.fetch_add(1, Ordering::Relaxed);
        let mut scopes = self.scopes.lock().unwrap_or_else(|e| e.into_inner());
        scopes.push(ScopeEntry {
            id,
            thread: std::thread::current().id(),
            filter,
            captured: None,
        });
        ErrorScopeGuard {
            hub: Arc::clone(self),
            id,
            popped: false,
            _not_send: PhantomData,
        }
    }

    /// Pushes a raw error scope and returns its numeric identifier (for compatibility adapters).
    #[must_use]
    pub fn push_scope_raw(&self, filter: ErrorFilter) -> u64 {
        let id = self.next_scope_id.fetch_add(1, Ordering::Relaxed);
        let mut scopes = self.scopes.lock().unwrap_or_else(|e| e.into_inner());
        scopes.push(ScopeEntry {
            id,
            thread: std::thread::current().id(),
            filter,
            captured: None,
        });
        id
    }

    /// Pops the innermost error scope on the current thread (compatibility helper).
    pub fn pop_latest_for_current_thread(&self) -> Option<Error> {
        let tid = std::thread::current().id();
        let mut scopes = self.scopes.lock().unwrap_or_else(|e| e.into_inner());
        let pos = scopes.iter().rposition(|entry| entry.thread == tid)?;
        scopes.remove(pos).captured
    }

    fn pop_scope_id(&self, id: u64, strict_lifo: bool) -> Option<Error> {
        let tid = std::thread::current().id();
        let mut scopes = self.scopes.lock().unwrap_or_else(|e| e.into_inner());
        let top_pos = scopes.iter().rposition(|entry| entry.thread == tid);
        if strict_lifo {
            let top = top_pos.expect("pop_error_scope called with no active error scope on this thread");
            assert_eq!(
                scopes[top].id, id,
                "error scopes must be popped in strict LIFO order"
            );
            return scopes.remove(top).captured;
        }
        let pos = scopes.iter().rposition(|entry| entry.id == id)?;
        scopes.remove(pos).captured
    }

    /// Registers the handler called when an error is not captured by an active scope.
    pub fn on_uncaptured_error(&self, handler: Arc<dyn UncapturedErrorHandler>) {
        *self.uncaptured.lock().unwrap_or_else(|e| e.into_inner()) = Some(handler);
    }

    fn try_deliver(&self, err: Error) -> Result<(), Error> {
        self.error_gen.fetch_add(1, Ordering::AcqRel);
        let filter = match &err {
            Error::OutOfMemory { .. } => ErrorFilter::OutOfMemory,
            Error::Validation { .. } => ErrorFilter::Validation,
            Error::Internal { .. } => ErrorFilter::Internal,
        };
        let tid = std::thread::current().id();
        {
            let mut scopes = self.scopes.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(scope) = scopes
                .iter_mut()
                .rev()
                .find(|s| s.thread == tid && s.filter == filter)
            {
                if scope.captured.is_none() {
                    scope.captured = Some(err);
                }
                return Ok(());
            }
        }
        let handler = self
            .uncaptured
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(cb) = handler {
            cb(err);
            return Ok(());
        }
        Err(err)
    }

    /// Attempts to deliver `err` to the innermost matching scope on the current thread or to the
    /// registered uncaptured error handler, returning `true` if handled and `false` if neither
    /// a matching scope nor an uncaptured handler is active.
    pub fn try_capture_or_dispatch(&self, err: Error) -> bool {
        self.try_deliver(err).is_ok()
    }

    /// Reports a structured [`Error`] into the innermost matching scope on the current thread, or
    /// dispatches it to the uncaptured error handler outside all locks.
    ///
    /// On native targets, if neither a matching scope nor an uncaptured error handler is active,
    /// this panics with `err` (matching Metal and `wgpu`'s default) unless the current thread is
    /// already unwinding.
    pub fn report(&self, err: Error) {
        if let Err(err) = self.try_deliver(err) {
            default_uncaptured_error(err);
        }
    }

    /// Reports a validation error message.
    pub fn report_validation(&self, description: impl Into<String>) {
        let description = description.into();
        let source = make_error_source(description.clone());
        self.report(Error::Validation { source, description });
    }

    /// Reports an out-of-memory error message.
    pub fn report_oom(&self, description: impl Into<String>) {
        let source = make_error_source(description.into());
        self.report(Error::OutOfMemory { source });
    }

    /// Reports an internal driver error message.
    pub fn report_internal(&self, description: impl Into<String>) {
        let description = description.into();
        let source = make_error_source(description.clone());
        self.report(Error::Internal { source, description });
    }

    /// Bumps the monotonic error generation counter without dispatching an error callback.
    #[inline]
    pub fn bump_error_gen(&self) {
        self.error_gen.fetch_add(1, Ordering::AcqRel);
    }

    /// Registers a one-shot callback invoked when the device is lost. If the device has already
    /// transitioned to `Lost`, the callback runs immediately outside the lock.
    pub fn set_device_lost_callback(&self, cb: DeviceLostCallback) {
        let (replaced, immediate) = {
            let mut state = self.loss.lock().unwrap_or_else(|e| e.into_inner());
            match &mut *state {
                LossState::Alive { callback } | LossState::PendingDestroy { callback, .. } => {
                    (callback.replace(cb), None)
                }
                LossState::Lost { reason, message } => (None, Some((*reason, message.clone(), cb))),
            }
        };
        drop(replaced);
        if let Some((reason, message, cb)) = immediate {
            cb(reason, message);
        }
    }

    /// Marks the device destroyed while deferring `is_lost()` and callback delivery until the next
    /// `poll()` calls [`Self::fire_pending_destroy_on_poll`].
    pub fn destroy(&self) {
        let mut state = self.loss.lock().unwrap_or_else(|e| e.into_inner());
        if let LossState::Alive { callback } = &mut *state {
            let cb = callback.take();
            *state = LossState::PendingDestroy {
                reason: DeviceLostReason::Destroyed,
                message: "Device was destroyed.".to_owned(),
                callback: cb,
            };
        }
    }

    /// Immediately marks the device lost (e.g. hardware `DXGI_ERROR_DEVICE_REMOVED` or
    /// `VK_ERROR_DEVICE_LOST`) and fires any registered lost callback outside the lock.
    pub fn mark_lost_now(&self, reason: DeviceLostReason, message: impl Into<String>) {
        let message = message.into();
        let to_fire = {
            let mut state = self.loss.lock().unwrap_or_else(|e| e.into_inner());
            match &mut *state {
                LossState::Alive { callback } | LossState::PendingDestroy { callback, .. } => {
                    let cb = callback.take();
                    *state = LossState::Lost {
                        reason,
                        message: message.clone(),
                    };
                    self.lost_flag.store(true, Ordering::Release);
                    self.error_gen.fetch_add(1, Ordering::AcqRel);
                    cb.map(|c| (c, reason, message))
                }
                LossState::Lost { .. } => None,
            }
        };
        if let Some((cb, reason, message)) = to_fire {
            cb(reason, message);
        }
    }

    /// Completes any deferred [`Self::destroy`] transition during `Device::poll`, flipping
    /// `is_lost()` to `true` and firing the registered device-lost callback outside the lock.
    pub fn fire_pending_destroy_on_poll(&self) -> bool {
        let to_fire = {
            let mut state = self.loss.lock().unwrap_or_else(|e| e.into_inner());
            match &mut *state {
                LossState::PendingDestroy {
                    reason,
                    message,
                    callback,
                } => {
                    let reason = *reason;
                    let message = core::mem::take(message);
                    let cb = callback.take();
                    *state = LossState::Lost {
                        reason,
                        message: message.clone(),
                    };
                    self.lost_flag.store(true, Ordering::Release);
                    self.error_gen.fetch_add(1, Ordering::AcqRel);
                    Some((cb, reason, message))
                }
                LossState::Alive { .. } | LossState::Lost { .. } => None,
            }
        };
        match to_fire {
            Some((Some(cb), reason, message)) => {
                cb(reason, message);
                true
            }
            Some((None, _, _)) => true,
            None => false,
        }
    }

    /// Whether the device has reported loss (`true` after immediate hardware loss or after
    /// `destroy()` + `poll()`).
    #[inline]
    #[must_use]
    pub fn is_lost(&self) -> bool {
        self.lost_flag.load(Ordering::Acquire)
    }

    /// Whether `destroy()` has been called or the device is already lost.
    #[must_use]
    pub fn is_destroyed_or_lost(&self) -> bool {
        if self.is_lost() {
            return true;
        }
        !matches!(
            *self.loss.lock().unwrap_or_else(|e| e.into_inner()),
            LossState::Alive { .. }
        )
    }

    /// Monotonic counter incremented on every reported error or device-loss transition.
    #[inline]
    #[must_use]
    pub fn error_gen(&self) -> u64 {
        self.error_gen.load(Ordering::Acquire)
    }
}

/// RAII handle returned by `Device::push_error_scope`, matching `wgpu::ErrorScopeGuard`.
///
/// Intentionally `!Send` because error scopes are bound to the pushing thread's LIFO stack.
pub struct ErrorScopeGuard {
    hub: Arc<ErrorHub>,
    id: u64,
    popped: bool,
    _not_send: PhantomData<*const ()>,
}

impl fmt::Debug for ErrorScopeGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ErrorScopeGuard")
            .field("id", &self.id)
            .field("popped", &self.popped)
            .finish()
    }
}

impl ErrorScopeGuard {
    /// Pops this error scope and returns a zero-allocation [`Ready`] future resolving to the first
    /// captured [`Error`], if any.
    pub fn pop(mut self) -> Ready<Option<Error>> {
        let captured = self.hub.pop_scope_id(self.id, true);
        self.popped = true;
        ready(captured)
    }
}

impl Drop for ErrorScopeGuard {
    fn drop(&mut self) {
        if !self.popped {
            let _ = self.hub.pop_scope_id(self.id, !std::thread::panicking());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicUsize;

    #[test]
    fn scope_nesting_filters_and_uncaptured_fallback() {
        let hub = ErrorHub::new();
        let uncaptured = Arc::new(AtomicUsize::new(0));
        let u2 = Arc::clone(&uncaptured);
        hub.on_uncaptured_error(Arc::new(move |_| {
            u2.fetch_add(1, Ordering::Relaxed);
        }));

        let outer_oom = hub.push_error_scope(ErrorFilter::OutOfMemory);
        let inner_val = hub.push_error_scope(ErrorFilter::Validation);
        hub.report_validation("first validation");
        hub.report_validation("second validation ignored by inner scope");
        hub.report_oom("oom captured by outer");
        hub.report_internal("uncaptured internal");

        let val_err = rune_core::task::block_on(inner_val.pop()).expect("validation captured");
        assert!(val_err.to_string().contains("first validation"));
        let oom_err = rune_core::task::block_on(outer_oom.pop()).expect("oom captured");
        assert!(oom_err.to_string().contains("oom captured by outer"));
        assert_eq!(uncaptured.load(Ordering::Relaxed), 1);
        assert_eq!(hub.error_gen(), 4);
    }

    #[test]
    fn destroy_defers_lost_callback_until_poll() {
        let hub = ErrorHub::new();
        let fired = Arc::new(Mutex::new(None::<(DeviceLostReason, String)>));
        let f2 = Arc::clone(&fired);
        hub.set_device_lost_callback(Box::new(move |reason, msg| {
            *f2.lock().unwrap() = Some((reason, msg));
        }));

        hub.destroy();
        assert!(!hub.is_lost(), "destroy must wait for poll before flipping is_lost");
        assert!(hub.is_destroyed_or_lost());
        assert!(fired.lock().unwrap().is_none());

        assert!(hub.fire_pending_destroy_on_poll());
        assert!(hub.is_lost());
        assert_eq!(
            fired.lock().unwrap().as_ref().map(|(r, _)| *r),
            Some(DeviceLostReason::Destroyed)
        );
        assert!(!hub.fire_pending_destroy_on_poll(), "second poll must not re-fire");

        // Late callback fires immediately once Lost.
        let late = Arc::new(AtomicBool::new(false));
        let l2 = Arc::clone(&late);
        hub.set_device_lost_callback(Box::new(move |reason, _| {
            assert_eq!(reason, DeviceLostReason::Destroyed);
            l2.store(true, Ordering::Relaxed);
        }));
        assert!(late.load(Ordering::Relaxed));
    }

    #[test]
    fn scopes_are_isolated_per_thread() {
        let hub = ErrorHub::new();
        let main_scope = hub.push_error_scope(ErrorFilter::Validation);
        let uncaptured = Arc::new(AtomicUsize::new(0));
        let u2 = Arc::clone(&uncaptured);
        hub.on_uncaptured_error(Arc::new(move |_| {
            u2.fetch_add(1, Ordering::Relaxed);
        }));

        let h2 = Arc::clone(&hub);
        std::thread::spawn(move || {
            h2.report_validation("from worker thread");
        })
        .join()
        .unwrap();

        assert!(rune_core::task::block_on(main_scope.pop()).is_none());
        assert_eq!(uncaptured.load(Ordering::Relaxed), 1);
    }

    #[test]
    #[should_panic(expected = "strict LIFO order")]
    fn out_of_order_scope_pop_panics() {
        let hub = ErrorHub::new();
        let outer = hub.push_error_scope(ErrorFilter::Validation);
        let _inner = hub.push_error_scope(ErrorFilter::OutOfMemory);
        drop(outer.pop());
    }

    #[test]
    #[should_panic(expected = "strict LIFO order")]
    fn out_of_order_scope_drop_panics() {
        let hub = ErrorHub::new();
        let outer = hub.push_error_scope(ErrorFilter::Validation);
        let _inner = hub.push_error_scope(ErrorFilter::OutOfMemory);
        drop(outer);
    }

    #[test]
    fn out_of_order_pop_unwind_cleans_up_both_scopes_without_zombie_leak() {
        let hub = ErrorHub::new();
        let uncaptured = Arc::new(AtomicUsize::new(0));
        let u2 = Arc::clone(&uncaptured);
        hub.on_uncaptured_error(Arc::new(move |_| {
            u2.fetch_add(1, Ordering::Relaxed);
        }));

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let outer = hub.push_error_scope(ErrorFilter::Validation);
            let _inner = hub.push_error_scope(ErrorFilter::OutOfMemory);
            drop(outer.pop());
        }));
        assert!(panicked.is_err(), "out-of-order pop must panic");

        assert!(
            hub.scopes.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
            "both error scopes must be removed during unwind"
        );
        assert!(hub.pop_latest_for_current_thread().is_none());

        hub.report_validation("validation after unwind");
        hub.report_oom("oom after unwind");
        assert_eq!(uncaptured.load(Ordering::Relaxed), 2);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn panic_text(payload: Box<dyn core::any::Any + Send>) -> String {
        if let Some(s) = payload.downcast_ref::<String>() {
            s.clone()
        } else if let Some(s) = payload.downcast_ref::<&'static str>() {
            (*s).to_owned()
        } else {
            String::new()
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn uncaptured_error_without_handler_panics() {
        let hub = ErrorHub::new();

        let val = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            hub.report_validation("missing vertex module");
        }))
        .expect_err("uncaptured validation error must panic without a handler");
        assert!(panic_text(val).contains("missing vertex module"));

        let internal = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            hub.report_internal("entry point 'missing' not found");
        }))
        .expect_err("uncaptured internal error must panic without a handler");
        assert!(panic_text(internal).contains("entry point 'missing' not found"));

        let oom = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            hub.report_oom("allocation failed");
        }))
        .expect_err("uncaptured OOM error must panic without a handler");
        assert!(panic_text(oom).contains("allocation failed"));

        assert_eq!(hub.error_gen(), 3);
        assert!(hub.scopes.lock().is_ok(), "scopes lock must not be poisoned");
        assert!(hub.uncaptured.lock().is_ok(), "uncaptured lock must not be poisoned");

        let seen = Arc::new(AtomicUsize::new(0));
        let seen_cb = Arc::clone(&seen);
        hub.on_uncaptured_error(Arc::new(move |_| {
            seen_cb.fetch_add(1, Ordering::Relaxed);
        }));
        hub.report_validation("handled after panic");
        assert_eq!(seen.load(Ordering::Relaxed), 1);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn uncaptured_error_during_unwind_does_not_double_panic() {
        struct ReportOnDrop(Arc<ErrorHub>);
        impl Drop for ReportOnDrop {
            fn drop(&mut self) {
                self.0.report_validation("error during unwind");
            }
        }

        let hub = ErrorHub::new();
        let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = ReportOnDrop(Arc::clone(&hub));
            panic!("primary panic");
        }))
        .expect_err("primary panic must propagate");
        assert_eq!(panic_text(err), "primary panic");
        assert_eq!(hub.error_gen(), 1);
    }

    #[test]
    fn try_capture_or_dispatch_returns_false_without_panicking() {
        let hub = ErrorHub::new();
        let err = Error::Validation {
            source: make_error_source("unhandled".to_owned()),
            description: "unhandled".to_owned(),
        };
        assert!(!hub.try_capture_or_dispatch(err));
        assert_eq!(hub.error_gen(), 1);
    }
}