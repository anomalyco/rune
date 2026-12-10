//! Host-side buffer trimming, re-entrancy-safe user-data access, and lower-bound Rust-heap
//! accounting for [`Session`].

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard, TryLockError};

use super::{Session, UserDataTable};

const RC_HEADER: usize = 2 * std::mem::size_of::<usize>();

/// Non-blocking `Mutex::try_lock` that recovers poisoned guards (matching `cached_runtime`)
/// and returns `None` only on `WouldBlock`.
pub(crate) fn try_lock_unpoisoned<T>(mutex: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Approximate Rust-heap bytes retained by the process-wide `bridge` runtime cache
/// (`RUNTIME_CACHE`) and compiled empty boot program (`EMPTY_PROGRAM_COMPILED`), deduplicating
/// shared `Arc` allocations against `seen_shared`.
///
/// Read-only: never initializes either cache eagerly and skips `RUNTIME_CACHE` if currently
/// locked.
pub(crate) fn cached_runtimes_retained_bytes_dedup(seen_shared: &mut HashSet<usize>) -> usize {
    let mut bytes = 0usize;
    if let Some(cache) = super::RUNTIME_CACHE.get()
        && let Some(map) = try_lock_unpoisoned(cache)
    {
        if seen_shared.insert(std::ptr::from_ref(cache).addr()) {
            let entry_bytes = std::mem::size_of::<(super::LimitsKey, psychoscript::Runtime)>() + 1;
            bytes = bytes.saturating_add(map.capacity().saturating_mul(entry_bytes));
        }
        for rt in map.values() {
            bytes = bytes.saturating_add(rt.retained_bytes_dedup(seen_shared));
        }
    }
    if let Some(Some(compiled)) = super::EMPTY_PROGRAM_COMPILED.get() {
        bytes = bytes.saturating_add(compiled.retained_bytes_dedup(seen_shared));
    }
    bytes
}

impl Session {
    /// Drains queued dropped roots, reclaims idle VM heap chunks and execution/root tables down to
    /// full-collection floors via [`psychoscript::LiveSession::trim_idle`], and invalidates cached
    /// `memory_bytes()`.
    #[inline]
    pub fn trim_idle(&mut self) {
        self.collect_pins();
        self.inner.trim_idle();
        self.last_heap_bytes.set(0);
    }

    /// Non-panicking variant of [`Session::with_user_data`] that returns `None` if the user-data
    /// map is already mutably borrowed on the call stack.
    pub(crate) fn try_with_user_data<T: Any + 'static, R>(
        &self,
        f: impl FnOnce(&T) -> R,
    ) -> Option<R> {
        let table = self.user_data_table()?;
        let map = table.try_borrow().ok()?;
        let item = map.get(&TypeId::of::<T>())?.downcast_ref::<T>()?;
        Some(f(item))
    }

    /// Non-panicking variant of [`Session::with_user_data_mut`] that returns `None` if the
    /// user-data map is already borrowed on the call stack.
    pub(crate) fn try_with_user_data_mut<T: Any + 'static, R>(
        &self,
        f: impl FnOnce(&mut T) -> R,
    ) -> Option<R> {
        let table = self.user_data_table()?;
        let mut map = table.try_borrow_mut().ok()?;
        let item = map.get_mut(&TypeId::of::<T>())?.downcast_mut::<T>()?;
        Some(f(item))
    }

    /// Drains queued dropped roots (invalidating cached `last_heap_bytes` when roots were
    /// released) and shrinks sparse per-session host user-data tables.
    pub(crate) fn trim_host_buffers(&mut self) {
        let had_roots = self.garbage.try_borrow().is_ok_and(|g| !g.is_empty());
        self.collect_pins();
        if had_roots {
            self.last_heap_bytes.set(0);
        }
        let Some(table) = self.user_data_table() else {
            return;
        };
        let Ok(mut map) = table.try_borrow_mut() else {
            return;
        };
        if map.is_empty() {
            if map.capacity() > 0 {
                map.shrink_to_fit();
            }
        } else {
            let cap = map.len().saturating_mul(2).max(4);
            if map.capacity() > cap {
                map.shrink_to(cap);
            }
        }
    }

    /// Lower-bound Rust-heap bytes owned by this session's Rune host wrappers (`garbage` root
    /// queue and `UserDataMap` including `Sched` tables), deduplicating shared `Rc` allocations
    /// via `seen_shared`. Does not include allocator metadata or opaque host user-data payloads.
    pub(crate) fn host_retained_bytes(&self, seen_shared: &mut HashSet<usize>) -> usize {
        let mut bytes = 0usize;
        if seen_shared.insert(Rc::as_ptr(&self.garbage) as usize) {
            bytes = bytes.saturating_add(
                RC_HEADER + std::mem::size_of::<RefCell<Vec<psychoscript::Root>>>(),
            );
            if let Ok(g) = self.garbage.try_borrow() {
                bytes = bytes.saturating_add(
                    g.capacity()
                        .saturating_mul(std::mem::size_of::<psychoscript::Root>()),
                );
            }
        }
        if let Some(table) = self.user_data_table()
            && seen_shared.insert(Rc::as_ptr(&table) as usize)
        {
            bytes = bytes.saturating_add(RC_HEADER + std::mem::size_of::<UserDataTable>());
            if let Ok(map) = table.try_borrow() {
                bytes = bytes.saturating_add(
                    map.capacity()
                        .saturating_mul(std::mem::size_of::<(TypeId, Box<dyn Any>)>() + 1),
                );
                if let Some(sched) = map
                    .get(&TypeId::of::<crate::task::Sched>())
                    .and_then(|b| b.downcast_ref::<crate::task::Sched>())
                {
                    bytes = bytes.saturating_add(sched.retained_bytes());
                }
            }
        }
        bytes
    }
}
