//! One-shot zero-leeway GCD wake timer (`DISPATCH_SOURCE_TYPE_TIMER` with `DISPATCH_TIMER_STRICT`)
//! and pure delay-nanosecond math for iOS `RuneView`'s `Tx::wake_at` scheduling.
//!
//! `dispatch_after_f` applies Apple's default timer coalescing leeway (10% of the requested delay),
//! which delays rested `Tx::wake_at` deadlines by one to three refreshes. A cancelable
//! `DISPATCH_SOURCE_TYPE_TIMER` with `DISPATCH_TIMER_STRICT` and `leeway = 0` fires on time and
//! releases its kernel timer immediately when superseded by touches, wakes, backgrounding, zero
//! layout, settled frames, or teardown.

/// Maximum delay (in seconds) clamped by [`wake_delay_ns`], matching the 1-hour wake ceiling.
pub(crate) const MAX_WAKE_TIMER_SECS: f64 = 3600.0;

/// Converts a requested wake delay in seconds into a nanosecond delta for `dispatch_time`.
///
/// - Non-finite values (`NaN`, `±inf`) return `None`.
/// - Zero or negative values return `Some(0)`.
/// - Positive finite values are clamped to [`MAX_WAKE_TIMER_SECS`] and rounded up with `.ceil()`
///   so floating-point subtraction error never fires 1 ns early before the deadline.
pub(crate) fn wake_delay_ns(secs: f64) -> Option<i64> {
    if !secs.is_finite() {
        return None;
    }
    if secs <= 0.0 {
        return Some(0);
    }
    Some((secs.min(MAX_WAKE_TIMER_SECS) * 1_000_000_000.0).ceil() as i64)
}

/// Captures the absolute wake deadline corresponding to `secs` from `now`, returning `None` for
/// non-finite values.
pub(crate) fn wake_deadline_from(
    now: crate::time::Instant,
    secs: f64,
) -> Option<crate::time::Instant> {
    let ns = wake_delay_ns(secs)?;
    let delta = std::time::Duration::from_nanos(ns as u64);
    Some(now.checked_add(delta).unwrap_or(now))
}

/// Returns the remaining seconds until `deadline` at `now`, saturating at `0.0`.
pub(crate) fn remaining_wake_secs(
    deadline: crate::time::Instant,
    now: crate::time::Instant,
) -> f64 {
    deadline.saturating_duration_since(now).as_secs_f64()
}

#[cfg(any(target_os = "ios", all(test, target_os = "macos")))]
#[allow(unsafe_code)]
mod apple {
    use std::ffi::c_void;
    use std::sync::Mutex;

    use super::wake_delay_ns;

    const DISPATCH_TIME_NOW: u64 = 0;
    const DISPATCH_TIME_FOREVER: u64 = u64::MAX;
    const DISPATCH_TIMER_STRICT: usize = 0x1;

    #[link(name = "System", kind = "dylib")]
    unsafe extern "C" {
        static _dispatch_main_q: u8;
        static _dispatch_source_type_timer: u8;
        fn dispatch_time(when: u64, delta: i64) -> u64;
        fn dispatch_source_create(
            source_type: *const c_void,
            handle: usize,
            mask: usize,
            queue: *mut c_void,
        ) -> *mut c_void;
        fn dispatch_set_context(object: *mut c_void, context: *mut c_void);
        fn dispatch_source_set_event_handler_f(
            source: *mut c_void,
            handler: extern "C" fn(*mut c_void),
        );
        fn dispatch_source_set_cancel_handler_f(
            source: *mut c_void,
            handler: extern "C" fn(*mut c_void),
        );
        fn dispatch_source_set_timer(
            source: *mut c_void,
            start: u64,
            interval: u64,
            leeway: u64,
        );
        fn dispatch_resume(object: *mut c_void);
        fn dispatch_source_cancel(source: *mut c_void);
        fn dispatch_release(object: *mut c_void);
        #[cfg(all(test, target_os = "macos"))]
        fn dispatch_queue_create(
            label: *const std::ffi::c_char,
            attr: *const c_void,
        ) -> *mut c_void;
    }

    type Job = Box<dyn FnOnce() + Send>;

    struct TimerContext {
        source: *mut c_void,
        job: Mutex<Option<Job>>,
    }

    extern "C" fn on_fire(raw: *mut c_void) {
        if raw.is_null() {
            return;
        }
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (source, job) = {
                // SAFETY: `raw` is the live `Box<TimerContext>` installed by `arm_raw_queue`,
                // guaranteed valid until `on_cancel` runs after all event handlers complete.
                let ctx = unsafe { &*raw.cast::<TimerContext>() };
                let job = ctx.job.lock().unwrap_or_else(|e| e.into_inner()).take();
                (ctx.source, job)
            };
            // SAFETY: `source` is the active dispatch source invoking this handler; libdispatch
            // retains it across `on_fire` and defers `on_cancel` until after `on_fire` returns,
            // so `job` may safely drop or replace the owning `DispatchWakeTimer` reentrantly.
            unsafe { dispatch_source_cancel(source) };
            if let Some(job) = job {
                job();
            }
        }))
        .is_err()
        {
            rune_core::eprintln_lossy!("rune: iOS wake timer handler panicked");
        }
    }

    extern "C" fn on_cancel(raw: *mut c_void) {
        if raw.is_null() {
            return;
        }
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: libdispatch guarantees `on_cancel` runs exactly once after cancellation once
            // no event handler is executing, transferring ownership of the leaked
            // `Box<TimerContext>` back.
            let ctx = unsafe { Box::from_raw(raw.cast::<TimerContext>()) };
            drop(ctx);
        }))
        .is_err()
        {
            rune_core::eprintln_lossy!("rune: iOS wake timer cancel handler panicked");
        }
    }

    /// Active one-shot, zero-leeway `DISPATCH_SOURCE_TYPE_TIMER` handle. Cancels and releases the
    /// kernel timer immediately on `Drop`.
    pub(crate) struct DispatchWakeTimer {
        source: *mut c_void,
    }

    // SAFETY: Apple's libdispatch guarantees `dispatch_source_cancel` and `dispatch_release` are
    // thread-safe, and `DispatchWakeTimer` exposes no interior shared access to `source`.
    unsafe impl Send for DispatchWakeTimer {}

    impl DispatchWakeTimer {
        /// Arms a one-shot, zero-leeway `DISPATCH_TIMER_STRICT` timer on the main dispatch queue.
        ///
        /// Returns `None` for non-finite delays (nothing scheduled), when `secs <= 0.0` (dispatched
        /// directly via [`crate::platform::main_queue::on_main`]), or if `dispatch_source_create`
        /// returns null (in which case the callback falls back to
        /// [`crate::platform::main_queue::on_main_after`] so a logical attempt is never orphaned).
        pub(crate) fn arm_main(secs: f64, f: impl FnOnce() + Send + 'static) -> Option<Self> {
            let delay_ns = wake_delay_ns(secs)?;
            if delay_ns == 0 {
                crate::platform::main_queue::on_main(f);
                return None;
            }
            let job: Job = Box::new(f);
            // SAFETY: `_dispatch_main_q` is libdispatch's process-lifetime main dispatch queue.
            match unsafe {
                Self::arm_raw_queue(
                    (&raw const _dispatch_main_q).cast_mut().cast::<c_void>(),
                    delay_ns,
                    job,
                )
            } {
                Ok(timer) => Some(timer),
                Err(job) => {
                    crate::platform::main_queue::on_main_after(
                        std::time::Duration::from_nanos(delay_ns as u64),
                        job,
                    );
                    None
                }
            }
        }

        /// Arms a one-shot, zero-leeway `DISPATCH_TIMER_STRICT` timer on a dedicated serial test
        /// queue so macOS unit tests can exercise real libdispatch timers without a running
        /// `NSApplication` main run loop.
        #[cfg(all(test, target_os = "macos"))]
        pub(crate) fn arm_on_queue(
            queue: &TestSerialQueue,
            secs: f64,
            f: impl FnOnce() + Send + 'static,
        ) -> Option<Self> {
            let delay_ns = wake_delay_ns(secs)?;
            // SAFETY: `queue.raw` is a live `dispatch_queue_t` owned by `queue` (and retained
            // internally by libdispatch for the lifetime of the created source).
            unsafe { Self::arm_raw_queue(queue.raw, delay_ns, Box::new(f)) }.ok()
        }

        /// # Safety
        /// `queue` must be a valid non-null `dispatch_queue_t`.
        unsafe fn arm_raw_queue(queue: *mut c_void, delay_ns: i64, job: Job) -> Result<Self, Job> {
            // SAFETY: `_dispatch_source_type_timer` is libdispatch's static timer source type, and
            // caller guarantees `queue` is a valid non-null `dispatch_queue_t`.
            let source = unsafe {
                dispatch_source_create(
                    (&raw const _dispatch_source_type_timer).cast::<c_void>(),
                    0,
                    DISPATCH_TIMER_STRICT,
                    queue,
                )
            };
            if source.is_null() {
                return Err(job);
            }
            let ctx = Box::into_raw(Box::new(TimerContext {
                source,
                job: Mutex::new(Some(job)),
            }));
            // SAFETY: `source` is a newly created suspended timer owned by `Self`. Installing
            // context, event handler, cancel handler, and one-shot strict deadline before
            // `dispatch_resume` ensures `on_cancel` reclaims `ctx` once either `on_fire` or `Drop`
            // cancels `source`.
            unsafe {
                dispatch_set_context(source, ctx.cast::<c_void>());
                dispatch_source_set_event_handler_f(source, on_fire);
                dispatch_source_set_cancel_handler_f(source, on_cancel);
                let start = dispatch_time(DISPATCH_TIME_NOW, delay_ns);
                dispatch_source_set_timer(source, start, DISPATCH_TIME_FOREVER, 0);
                dispatch_resume(source);
            }
            Ok(Self { source })
        }
    }

    impl Drop for DispatchWakeTimer {
        fn drop(&mut self) {
            // SAFETY: `self.source` was resumed in `arm_raw_queue`; cancelling is idempotent and
            // triggers `on_cancel` to free `TimerContext` after any in-flight handler completes,
            // and `dispatch_release` drops our ownership reference.
            unsafe {
                dispatch_source_cancel(self.source);
                dispatch_release(self.source);
            }
        }
    }

    /// RAII serial GCD queue for macOS unit tests.
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) struct TestSerialQueue {
        raw: *mut c_void,
    }

    // SAFETY: Apple's libdispatch queues are thread-safe to target and release from any thread.
    #[cfg(all(test, target_os = "macos"))]
    unsafe impl Send for TestSerialQueue {}
    // SAFETY: Apple's libdispatch queues are thread-safe to share across threads.
    #[cfg(all(test, target_os = "macos"))]
    unsafe impl Sync for TestSerialQueue {}

    #[cfg(all(test, target_os = "macos"))]
    impl TestSerialQueue {
        pub(crate) fn new(label: &std::ffi::CStr) -> Self {
            // SAFETY: `label` is a valid NUL-terminated C string; `NULL` selects a serial queue
            // (`DISPATCH_QUEUE_SERIAL`).
            let raw = unsafe { dispatch_queue_create(label.as_ptr(), std::ptr::null()) };
            assert!(!raw.is_null(), "dispatch_queue_create returned null");
            Self { raw }
        }
    }

    #[cfg(all(test, target_os = "macos"))]
    impl Drop for TestSerialQueue {
        fn drop(&mut self) {
            // SAFETY: `self.raw` is a live queue returned by `dispatch_queue_create`.
            unsafe { dispatch_release(self.raw) };
        }
    }
}

#[cfg(any(target_os = "ios", all(test, target_os = "macos")))]
pub(crate) use apple::DispatchWakeTimer;
#[cfg(all(test, target_os = "macos"))]
pub(crate) use apple::TestSerialQueue;
