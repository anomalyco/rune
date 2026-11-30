//! Shared state behind a mutex, read and written without letting one caller's panic poison it
//! for every later one.

use std::sync::{Mutex, MutexGuard};

/// The guard of `m`, even after a panic left `m` poisoned: the panic was one caller's, and the
/// value it guarded is still every later request's to read and write.
pub fn lock_unpoisoned<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
