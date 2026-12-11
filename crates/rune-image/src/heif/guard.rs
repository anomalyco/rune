//! Generic RAII drop guard for FFI handles so every C resource releases on normal exit,
//! early error return, and panic unwind without leaks or double-frees.
#![forbid(unsafe_code)]

/// Owns a handle `T` and runs its `release` callback exactly once when dropped.
pub(super) struct ScopedHandle<T, F: FnOnce(T)> {
    value: Option<T>,
    release: Option<F>,
}

impl<T, F: FnOnce(T)> ScopedHandle<T, F> {
    /// Wraps `value` so `release(value)` runs automatically when the guard leaves scope.
    pub(super) fn new(value: T, release: F) -> Self {
        Self {
            value: Some(value),
            release: Some(release),
        }
    }

    /// Borrows the wrapped handle while the guard is live.
    pub(super) fn get(&self) -> &T {
        self.value.as_ref().expect("ScopedHandle value is live until Drop")
    }
}

impl<T, F: FnOnce(T)> Drop for ScopedHandle<T, F> {
    fn drop(&mut self) {
        if let (Some(value), Some(release)) = (self.value.take(), self.release.take()) {
            release(value);
        }
    }
}