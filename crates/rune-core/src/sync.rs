//! Shared state behind a mutex or read-write lock, read and written without letting one
//! caller's panic poison it for every later one.

use std::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// The guard of `m`, even after a panic left `m` poisoned: the panic was one caller's, and the
/// value it guarded is still every later request's to read and write.
pub fn lock_unpoisoned<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The read guard of `l`, even after a panic left `l` poisoned: the panic was one writer's, and
/// the value it guarded is still every later reader's.
pub fn read_unpoisoned<T>(l: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The write guard of `l`, even after a panic left `l` poisoned: the panic was one caller's, and
/// the value it guarded is still every later reader's and writer's.
pub fn write_unpoisoned<T>(l: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    l.write().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_panicking_holder_leaves_a_mutexes_value_reachable() {
        let m = Arc::new(Mutex::new(7));
        let holder = m.clone();
        let panicked = std::thread::spawn(move || {
            let _guard = holder.lock().unwrap();
            panic!("the holder panics mid-update");
        })
        .join();
        assert!(panicked.is_err(), "the holder thread must have panicked");
        assert!(m.is_poisoned(), "the panic must have poisoned the mutex");
        assert_eq!(*lock_unpoisoned(&m), 7, "a later reader gets the value instead of a second panic");
        *lock_unpoisoned(&m) = 8;
        assert_eq!(*lock_unpoisoned(&m), 8, "and may write it");
    }

    #[test]
    fn a_panicking_writer_leaves_a_read_write_locks_value_readable() {
        let l = Arc::new(RwLock::new(7));
        let holder = l.clone();
        let panicked = std::thread::spawn(move || {
            let _guard = holder.write().unwrap();
            panic!("the writer panics mid-update");
        })
        .join();
        assert!(panicked.is_err(), "the writer thread must have panicked");
        assert!(l.is_poisoned(), "the panic must have poisoned the lock");
        assert_eq!(*read_unpoisoned(&l), 7, "a later reader gets the value instead of a second panic");
    }

    #[test]
    fn a_panicking_writer_leaves_a_read_write_locks_value_writable() {
        let l = Arc::new(RwLock::new(7));
        let holder = l.clone();
        let _ = std::thread::spawn(move || {
            let _guard = holder.write().unwrap();
            panic!("the writer panics mid-update");
        })
        .join();
        *write_unpoisoned(&l) = 8;
        assert_eq!(*read_unpoisoned(&l), 8, "and may write it");
    }
}
