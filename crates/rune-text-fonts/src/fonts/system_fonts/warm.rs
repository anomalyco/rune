//! Process-wide shared lazy cache with idempotent background prewarming, used by the fontconfig
//! backend so the system font collection is built at most once per process and can be warmed off
//! the UI thread without ever starting a duplicate build.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Process-wide lazily initialized `T` behind a `Mutex`, with opt-in background prewarming and
/// safe idle eviction ([`Self::evict`]).
///
/// Concurrent callers of [`Self::with`] and [`Self::prewarm`] coalesce onto a single `init` call
/// under the mutex, so layout waiting on an in-flight warm-up never starts a second build.
#[cfg_attr(not(any(all(unix, not(target_vendor = "apple"), not(target_os = "android")), any(test, feature = "test-hooks"))), allow(dead_code))]
pub struct WarmSlot<T> {
    value: Mutex<Option<T>>,
    started: AtomicBool,
    prewarming: AtomicBool,
    evict_after_prewarm: AtomicBool,
    present: AtomicBool,
}

#[cfg_attr(not(any(all(unix, not(target_vendor = "apple"), not(target_os = "android")), any(test, feature = "test-hooks"))), allow(dead_code))]
impl<T: Send + 'static> WarmSlot<T> {
    pub const fn new() -> Self {
        Self {
            value: Mutex::new(None),
            started: AtomicBool::new(false),
            prewarming: AtomicBool::new(false),
            evict_after_prewarm: AtomicBool::new(false),
            present: AtomicBool::new(false),
        }
    }

    /// Runs `f` with mutable access to the shared value, initializing it with `init` when absent
    /// (or waiting if another thread is already initializing it).
    pub fn with<R>(&self, init: fn() -> T, f: impl FnOnce(&mut T) -> R) -> R {
        let mut guard = self.value.lock().unwrap_or_else(|e| e.into_inner());
        let val = guard.get_or_insert_with(|| {
            let built = init();
            self.present.store(true, Ordering::Release);
            built
        });
        f(val)
    }

    /// Drops the cached value on idle rest and invokes `on_evict` while holding the slot lock so
    /// concurrent rebuilds can never race with gauge updates.
    ///
    /// If a background prewarm worker is currently active, arms deferred eviction so the worker
    /// drops the value as soon as prewarming completes. Returns `true` when a live value was
    /// dropped immediately.
    pub fn evict(&self, on_evict: impl FnOnce()) -> bool {
        if self.prewarming.load(Ordering::Acquire) {
            self.evict_after_prewarm.store(true, Ordering::Release);
            if self.prewarming.load(Ordering::Acquire) {
                return false;
            }
        }
        if !self.present.load(Ordering::Acquire) {
            self.evict_after_prewarm.store(false, Ordering::Release);
            return false;
        }
        let Ok(mut guard) = self.value.try_lock() else {
            return false;
        };
        if self.prewarming.load(Ordering::Acquire) {
            self.evict_after_prewarm.store(true, Ordering::Release);
            return false;
        }
        self.evict_after_prewarm.store(false, Ordering::Release);
        let dropped = guard.take().is_some();
        if dropped {
            self.present.store(false, Ordering::Release);
            on_evict();
        }
        dropped
    }

    /// Starts initializing the shared value on a background thread named `thread_name` when
    /// `enabled()` is true and warm-up has not already started or completed.
    ///
    /// Returns immediately without blocking the calling thread. Calling again after warm-up has
    /// started (or once the value is already initialized) does nothing.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn prewarm(&'static self, thread_name: &str, enabled: fn() -> bool, init: fn() -> T) {
        self.prewarm_and_then(thread_name, enabled, init, || {}, || {});
    }

    /// Like [`Self::prewarm`], running `after` on the same background worker immediately after the
    /// shared value is initialized (so common follow-up queries warm without spawning a second
    /// thread). If [`Self::evict`] was requested while prewarming ran, drops the value under the
    /// slot lock and invokes `on_evict` as soon as the worker finishes.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn prewarm_and_then(
        &'static self,
        thread_name: &str,
        enabled: fn() -> bool,
        init: fn() -> T,
        after: fn(),
        on_evict: fn(),
    ) {
        if !enabled() {
            return;
        }
        if self.started.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return;
        }
        self.evict_after_prewarm.store(false, Ordering::Release);
        self.prewarming.store(true, Ordering::Release);
        let spawned = std::thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || {
                // Clear `prewarming` on every exit, run any deferred eviction under the lock, and
                // reset `started` if `enabled()` turned false or `init` panicked so a later call
                // can retry.
                struct ResetOnExit<T: Send + 'static> {
                    slot: &'static WarmSlot<T>,
                    on_evict: fn(),
                    reset_started: bool,
                }
                impl<T: Send + 'static> Drop for ResetOnExit<T> {
                    fn drop(&mut self) {
                        self.slot.prewarming.store(false, Ordering::Release);
                        if self.slot.evict_after_prewarm.swap(false, Ordering::AcqRel) {
                            let mut guard = self.slot.value.lock().unwrap_or_else(|e| e.into_inner());
                            if guard.take().is_some() {
                                self.slot.present.store(false, Ordering::Release);
                                (self.on_evict)();
                            }
                        }
                        if self.reset_started {
                            self.slot.started.store(false, Ordering::Release);
                        }
                    }
                }
                let mut reset = ResetOnExit { slot: self, on_evict, reset_started: true };
                if !enabled() {
                    return;
                }
                {
                    let mut guard = self.value.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.is_none() {
                        *guard = Some(init());
                        self.present.store(true, Ordering::Release);
                    }
                }
                if enabled() {
                    after();
                }
                reset.reset_started = false;
            });
        if spawned.is_err() {
            self.prewarming.store(false, Ordering::Release);
            self.evict_after_prewarm.store(false, Ordering::Release);
            self.started.store(false, Ordering::Release);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_initialized(&self) -> bool {
        self.present.load(Ordering::Acquire)
    }
}

// Compile-time check that FontCollection (and FontconfigSystem on Linux/BSD) remain Send so
// WarmSlot is always shareable across threads.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<crate::fonts::collection::FontCollection>();
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    assert_send::<super::fontconfig_ffi::FontconfigSystem>();
};
