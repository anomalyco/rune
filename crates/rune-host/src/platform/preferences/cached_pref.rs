//! One-shot off-UI-thread caches for Linux fallback preference reads when the `dbus` feature is
//! disabled ([`CachedPref`], plus the reduced-motion and double-click wrappers), so launch, focus,
//! and redraws never touch the filesystem or `dlopen` libgio on the UI thread.

use super::{DEFAULT_DOUBLE_CLICK_MS, clamp_double_click_ms, left_to_app};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CacheState<T> {
    /// No worker started yet.
    Unstarted,
    /// Worker is reading the platform setting; `timed_out` records that at least one caller
    /// returned `default` before the worker finished.
    Pending { timed_out: bool },
    /// Worker finished and stored the resolved setting; `late_changed` is true when a caller
    /// already returned `default` and the resolved setting differs from it.
    Ready { value: T, late_changed: bool },
}

/// One-shot off-UI-thread cache for Linux fallback preference reads when `dbus` is disabled:
/// spawns one short-lived worker thread per process, waits at most `FIRST_ANSWER` so launch does
/// not stall, and notifies open windows if a non-default answer arrives after that wait expires.
#[doc(hidden)] pub struct CachedPref<T: Copy + Eq + Send + Sync + 'static> {
    default: T,
    state: std::sync::Mutex<CacheState<T>>,
    ready: std::sync::Condvar,
}

impl<T: Copy + Eq + Send + Sync + 'static> CachedPref<T> {
    #[doc(hidden)] pub const FIRST_ANSWER: std::time::Duration = std::time::Duration::from_millis(100);

    #[doc(hidden)] pub const fn new(default: T) -> Self {
        Self {
            default,
            state: std::sync::Mutex::new(CacheState::Unstarted),
            ready: std::sync::Condvar::new(),
        }
    }

    #[doc(hidden)] pub fn get_or_init_with(
        &'static self,
        name: &'static str,
        wait: std::time::Duration,
        read: impl FnOnce() -> T + Send + 'static,
        on_late: impl FnOnce() + Send + 'static,
    ) -> T {
        if left_to_app() {
            return self.default;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match *state {
            CacheState::Ready { value, .. } => return value,
            CacheState::Pending { ref mut timed_out } => {
                *timed_out = true;
                return self.default;
            }
            CacheState::Unstarted => *state = CacheState::Pending { timed_out: false },
        }
        let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
            let value = std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).unwrap_or(self.default);
            let notify_late = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let was_timed_out = matches!(*state, CacheState::Pending { timed_out: true });
                let late_changed = was_timed_out && value != self.default;
                *state = CacheState::Ready { value, late_changed };
                self.ready.notify_all();
                late_changed
            };
            if notify_late {
                on_late();
            }
        });
        if spawned.is_err() {
            *state = CacheState::Ready { value: self.default, late_changed: false };
            self.ready.notify_all();
            return self.default;
        }
        let (mut state, _) = self
            .ready
            .wait_timeout_while(state, wait, |s| matches!(*s, CacheState::Pending { .. }))
            .unwrap_or_else(|e| e.into_inner());
        match *state {
            CacheState::Ready { value, .. } => value,
            CacheState::Pending { ref mut timed_out } => {
                *timed_out = true;
                self.default
            }
            CacheState::Unstarted => self.default,
        }
    }

    #[doc(hidden)] pub fn late_changed(&self) -> bool {
        matches!(
            *self.state.lock().unwrap_or_else(|e| e.into_inner()),
            CacheState::Ready { late_changed: true, .. }
        )
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn is_unstarted(&self) -> bool {
        matches!(*self.state.lock().unwrap_or_else(|e| e.into_inner()), CacheState::Unstarted)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn wait_ready(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !matches!(*state, CacheState::Ready { .. }) {
            state = self.ready.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// One-shot off-UI-thread cache for the Linux fallback reduced-motion read when the `dbus`
/// feature is disabled: spawns one short-lived worker thread per process so focus changes never
/// touch the filesystem or `dlopen` libgio on the UI thread.
#[doc(hidden)] pub struct CachedReducedMotion(CachedPref<bool>);

impl CachedReducedMotion {
    #[doc(hidden)] pub const fn new() -> Self {
        Self(CachedPref::new(false))
    }

    #[doc(hidden)] pub fn get_or_init_notifying(&'static self, read: fn() -> bool, on_late: fn()) -> bool {
        self.0.get_or_init_with("rune-reduced-motion", CachedPref::<bool>::FIRST_ANSWER, read, on_late)
    }

    #[doc(hidden)] pub fn late_changed(&self) -> bool {
        self.0.late_changed()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn get_or_init(&'static self, read: fn() -> bool) -> bool {
        self.get_or_init_notifying(read, || {})
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn get_or_init_with(
        &'static self,
        wait: std::time::Duration,
        read: impl FnOnce() -> bool + Send + 'static,
        on_late: impl FnOnce() + Send + 'static,
    ) -> bool {
        self.0.get_or_init_with("rune-reduced-motion", wait, read, on_late)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn is_unstarted(&self) -> bool {
        self.0.is_unstarted()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn wait_ready(&self) {
        self.0.wait_ready();
    }
}

/// One-shot off-UI-thread cache for the Linux fallback double-click interval when the `dbus`
/// feature is disabled: spawns one short-lived worker thread per process so window creation or
/// redraws never touch the filesystem or `dlopen` libgio on the UI thread.
#[doc(hidden)] pub struct CachedDoubleClick(CachedPref<u32>);

impl CachedDoubleClick {
    #[doc(hidden)] pub const fn new() -> Self {
        Self(CachedPref::new(DEFAULT_DOUBLE_CLICK_MS))
    }

    #[doc(hidden)] pub fn get_or_init_notifying(&'static self, read: fn() -> Option<u32>, on_late: fn()) -> f64 {
        let ms = self.0.get_or_init_with(
            "rune-double-click",
            CachedPref::<u32>::FIRST_ANSWER,
            move || read().and_then(clamp_double_click_ms).unwrap_or(DEFAULT_DOUBLE_CLICK_MS),
            on_late,
        );
        f64::from(ms) / 1000.0
    }

    #[doc(hidden)] pub fn late_changed(&self) -> bool {
        self.0.late_changed()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn get_or_init(&'static self, read: fn() -> Option<u32>) -> f64 {
        self.get_or_init_notifying(read, || {})
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn get_or_init_with(
        &'static self,
        wait: std::time::Duration,
        read: impl FnOnce() -> Option<u32> + Send + 'static,
        on_late: impl FnOnce() + Send + 'static,
    ) -> f64 {
        let ms = self.0.get_or_init_with(
            "rune-double-click",
            wait,
            move || read().and_then(clamp_double_click_ms).unwrap_or(DEFAULT_DOUBLE_CLICK_MS),
            on_late,
        );
        f64::from(ms) / 1000.0
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn is_unstarted(&self) -> bool {
        self.0.is_unstarted()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn wait_ready(&self) {
        self.0.wait_ready();
    }
}
