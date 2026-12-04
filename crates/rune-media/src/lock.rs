//! Poison-free mutexes: a panicking decoder thread must never turn into a panic on the UI
//! thread that finds the lock poisoned.

/// Locks `m` through [`rune_core::sync::lock_unpoisoned`], taking back the data a panicking
/// thread left behind instead of panicking on it.
pub(crate) use rune_core::sync::lock_unpoisoned as lock;
