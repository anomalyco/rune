//! Poison-free mutexes: a panicking decoder thread must never turn into a panic on the UI
//! thread that finds the lock poisoned.

use std::sync::{Mutex, MutexGuard};

/// Locks `m`, taking back the data a panicking thread left behind instead of panicking on it.
#[inline]
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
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
    }
}
