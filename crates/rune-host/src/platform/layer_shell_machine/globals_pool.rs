//! Per-display weak pool and shared-queue drain generation tracker for Wayland layer-shell
//! globals, kept cross-platform so its lifecycle, dead-entry eviction, pointer-reuse safety, and
//! peer-queue pending detection are tested on every host without a Wayland compositor.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use rune_core::fx::FxHashMap;

/// Weakly caches one shared value per foreign display pointer (`usize`) so every layer surface
/// and overlay on the same connection reuses one registry and one bound set of globals, and drops
/// them cleanly once the last holder goes away.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub struct DisplayPool<T> {
    #[doc(hidden)] pub entries: Mutex<FxHashMap<usize, PoolSlot<T>>>,
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub struct PoolSlot<T> {
    #[doc(hidden)] pub current: Option<Weak<T>>,
    /// Previously cached entries evicted or replaced while still strongly held by callers, kept
    /// weakly so `close(key, ...)` reaches every live instance created for `key`.
    #[doc(hidden)] pub retired: Vec<Weak<T>>,
    /// Incremented on every `close(key, ...)` call so a concurrent in-flight `create()` discards
    /// its result through `on_closed` rather than caching a handle for a closed display.
    closed_epoch: u64,
    in_flight: usize,
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
impl<T> PoolSlot<T> {
    #[doc(hidden)] pub fn new() -> Self {
        Self { current: None, retired: Vec::new(), closed_epoch: 0, in_flight: 0 }
    }

    fn is_empty(&self) -> bool {
        self.current.is_none() && self.retired.is_empty() && self.in_flight == 0
    }

    fn retire_current(&mut self) {
        self.retired.retain(|w| w.strong_count() > 0);
        if let Some(prev) = self.current.take()
            && prev.strong_count() > 0
        {
            self.retired.push(prev);
        }
    }
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
struct InFlightGuard<'a, T> {
    #[doc(hidden)] pub entries: &'a Mutex<FxHashMap<usize, PoolSlot<T>>>,
    #[doc(hidden)] pub key: usize,
    armed: bool,
}

impl<T> Drop for InFlightGuard<'_, T> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut map = self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = map.get_mut(&self.key) {
            slot.in_flight = slot.in_flight.saturating_sub(1);
            if slot.is_empty() {
                map.remove(&self.key);
            }
        }
    }
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
impl<T> DisplayPool<T> {
    #[doc(hidden)] pub fn new() -> Self {
        Self { entries: Mutex::new(FxHashMap::default()) }
    }

    /// Returns the live shared entry for `key` if one exists and passes `is_alive`, otherwise
    /// invokes `create` **without holding the pool lock** (so a blocking Wayland roundtrip never
    /// blocks other keys or re-entrant teardowns) and caches the result weakly.
    ///
    /// If `close(key, ...)` runs while `create` is in flight, invokes `on_closed` on the newly
    /// created value before dropping it and returns `None`.
    #[doc(hidden)] pub fn acquire(
        &self,
        key: usize,
        is_alive: impl Fn(&T) -> bool,
        create: impl FnOnce() -> Option<T>,
        on_closed: impl FnOnce(&T),
    ) -> Option<Arc<T>> {
        let (start_epoch, stale) = {
            let mut map = self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(slot) = map.get_mut(&key) {
                match slot.current.as_ref().and_then(Weak::upgrade) {
                    Some(existing) if is_alive(&existing) => return Some(existing),
                    stale => {
                        slot.retire_current();
                        slot.in_flight += 1;
                        (slot.closed_epoch, stale)
                    }
                }
            } else {
                let mut slot = PoolSlot::new();
                slot.in_flight = 1;
                map.insert(key, slot);
                (0, None)
            }
        };
        drop(stale);

        let mut guard = InFlightGuard { entries: &self.entries, key, armed: true };
        let created = Arc::new(create()?);

        enum Decision<T> {
            Use { chosen: Arc<T>, stale: Option<Arc<T>> },
            Reuse { existing: Arc<T>, unused: Arc<T> },
            Closed(Arc<T>),
        }

        let decision = {
            let mut map = self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.armed = false;
            let slot = map.entry(key).or_insert_with(PoolSlot::new);
            slot.in_flight = slot.in_flight.saturating_sub(1);
            if slot.closed_epoch != start_epoch {
                if slot.is_empty() {
                    map.remove(&key);
                }
                Decision::Closed(created)
            } else {
                match slot.current.as_ref().and_then(Weak::upgrade) {
                    Some(existing) if is_alive(&existing) => {
                        Decision::Reuse { existing, unused: created }
                    }
                    stale => {
                        slot.retire_current();
                        slot.current = Some(Arc::downgrade(&created));
                        Decision::Use { chosen: created, stale }
                    }
                }
            }
        };

        match decision {
            Decision::Use { chosen, stale } => {
                drop(stale);
                Some(chosen)
            }
            Decision::Reuse { existing, unused } => {
                drop(unused);
                Some(existing)
            }
            Decision::Closed(dead) => {
                on_closed(&dead);
                drop(dead);
                None
            }
        }
    }

    /// Returns the currently cached live entry for `key`, if any, without creating or evicting it.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn get(&self, key: usize) -> Option<Arc<T>> {
        let map = self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get(&key).and_then(|slot| slot.current.as_ref()).and_then(Weak::upgrade)
    }

    /// Marks `key` closed: advances its close epoch (so any concurrent in-flight `acquire`
    /// invokes `on_closed` and drops its result) and calls `mark_dead` on every live entry for
    /// `key`, including previously evicted/retired entries still held by callers.
    #[doc(hidden)] pub fn close(&self, key: usize, mut mark_dead: impl FnMut(&T)) {
        let live = {
            let mut map = self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(slot) = map.get_mut(&key) else {
                return;
            };
            slot.closed_epoch = slot.closed_epoch.wrapping_add(1);
            let mut live = Vec::with_capacity(1 + slot.retired.len());
            if let Some(ref w) = slot.current {
                if let Some(arc) = w.upgrade() {
                    live.push(arc);
                } else {
                    slot.current = None;
                }
            }
            slot.retired.retain(|w| match w.upgrade() {
                Some(arc) => {
                    live.push(arc);
                    true
                }
                None => false,
            });
            if slot.is_empty() {
                map.remove(&key);
            }
            live
        };
        for entry in &live {
            mark_dead(entry);
        }
        drop(live);
    }

    /// Removes `ptr` from `key`'s active or retired tracking without disturbing a fresh
    /// replacement at the same display address, pruning the map entry once nothing remains live
    /// or in flight.
    #[doc(hidden)] pub fn release(&self, key: usize, ptr: *const T) {
        let mut map = self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(slot) = map.get_mut(&key) else {
            return;
        };
        if slot.current.as_ref().is_some_and(|w| std::ptr::eq(w.as_ptr(), ptr)) {
            slot.current = None;
        }
        slot.retired.retain(|w| !std::ptr::eq(w.as_ptr(), ptr) && w.strong_count() > 0);
        if slot.is_empty() {
            map.remove(&key);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len()
    }
}

/// Tracks inner-queue drains on a shared `wayland_client::Connection`.
///
/// When multiple `EventQueue`s share one foreign `Backend`, any queue's `dispatch_inner_queue`
/// moves buffered libwayland events for *every* peer queue into those peers' Rust buffers, leaving
/// libwayland's C queue empty so `prepare_read()` on a peer returns `Some`. Bumping a monotonic
/// generation whenever `dispatch_inner_queue` moves `> 0` events ensures each peer still reports
/// pending events until it dispatches its own queue.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub struct DrainTracker {
    #[doc(hidden)] pub inner_drain_gen: AtomicU64,
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
impl DrainTracker {
    #[doc(hidden)] pub const fn new() -> Self {
        Self { inner_drain_gen: AtomicU64::new(0) }
    }

    /// Records that `dispatch_inner_queue` moved `moved` events from libwayland's C queue into
    /// Rust `EventQueue` buffers.
    #[doc(hidden)] pub fn note_inner_drain(&self, moved: usize) {
        if moved > 0 {
            self.inner_drain_gen.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Current inner-drain generation, saved by each queue after draining its own buffer.
    #[doc(hidden)] pub fn generation(&self) -> u64 {
        self.inner_drain_gen.load(Ordering::Acquire)
    }

    /// True when either libwayland's C queue still has unread events (`c_queue_pending`) or
    /// another queue drained the C queue since this queue last dispatched (`seen_gen != current`).
    #[doc(hidden)] pub fn has_pending(&self, seen_gen: u64, c_queue_pending: bool) -> bool {
        c_queue_pending || seen_gen != self.generation()
    }
}
