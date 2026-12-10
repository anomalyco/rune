//! Poison-free mutexes: a panicking decoder thread must never turn into a panic on the UI
//! thread that finds the lock poisoned.

use std::sync::{Mutex, MutexGuard, TryLockError};

/// Locks `m`, taking back the data a panicking thread left behind instead of panicking on it.
#[inline]
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Attempts to lock `m` without blocking, recovering the data if a panicking thread poisoned it.
/// Returns `None` only when another thread currently holds the lock.
#[inline]
pub(crate) fn try_lock<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_panicking_holder_leaves_the_value_reachable() {
        let m = Arc::new(Mutex::new(7));
        let holder = m.clone();
        let panicked = std::thread::spawn(move || {
            let _guard = holder.lock().unwrap();
            panic!("the holder panics mid-update");
        })
        .join();
        assert!(panicked.is_err(), "the holder thread must have panicked");
        assert!(m.lock().is_err(), "the panic must have poisoned the mutex");
        assert_eq!(*lock(&m), 7, "a later reader gets the value instead of a second panic");
        assert_eq!(*try_lock(&m).unwrap(), 7, "try_lock recovers a poisoned mutex");
    }

    #[test]
    fn try_lock_returns_none_when_contended() {
        let m = Mutex::new(42);
        let guard = lock(&m);
        assert!(try_lock(&m).is_none());
        drop(guard);
        assert_eq!(*try_lock(&m).unwrap(), 42);
    }
}
