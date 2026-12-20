//! Shared generation-fenced hub and deterministic ingress queue for [`RetainedRegion`](super::RetainedRegion).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::sync::lock_unpoisoned;

use super::{MountEffect, MountEvent, MountPhase, NEXT_REGION_ID, RegionSubscription, step_mount};

/// Deterministic, deduplicated ingress queue of generation-fenced invalidations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct IngressEntry {
    pub id: u64,
    #[doc(hidden)] pub generation: u64,
    pub seq: u64,
}

/// Leaf lock: `RegionHub::state -> IngressQueue::entries`.
///
/// Methods here never acquire `RegionHub::state` or invoke user callbacks; predicates passed to
/// `has_live` and `prune_and_has_live` must stay lock-free (reading only atomic generations).
#[doc(hidden)] pub struct IngressQueue {
    next_seq: AtomicU64,
    entries: Mutex<Vec<IngressEntry>>,
}

impl Default for IngressQueue {
    fn default() -> Self {
        Self {
            next_seq: AtomicU64::new(1),
            entries: Mutex::new(Vec::new()),
        }
    }
}

impl IngressQueue {
    /// Records `(id, generation)` preserving first-seen ingress order when coalescing duplicate
    /// invalidations of the same mount generation. Bounded to at most one entry per region id.
    fn push(&self, id: u64, generation: u64) {
        let mut entries = lock_unpoisoned(&self.entries);
        if let Some(pos) = entries.iter().position(|e| e.id == id) {
            let existing = entries[pos].generation;
            if existing >= generation {
                // Same generation: coalesce while preserving original ingress order.
                // Newer generation already queued: discard stale late message.
                return;
            }
            entries.remove(pos);
        }
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        entries.push(IngressEntry { id, generation, seq });
    }

    /// Rebinds any queued invalidation for `(id, from_gen)` to `to_gen` in place while preserving
    /// its original `seq` ingress order, and drops stale entries strictly older than `from_gen`.
    pub(crate) fn rebind_generation(&self, id: u64, from_gen: u64, to_gen: u64) {
        let mut entries = lock_unpoisoned(&self.entries);
        entries.retain_mut(|e| {
            if e.id != id {
                return true;
            }
            if e.generation == from_gen {
                e.generation = to_gen;
                true
            } else {
                e.generation > from_gen
            }
        });
    }

    #[doc(hidden)] pub fn purge(&self, id: u64) {
        let mut entries = lock_unpoisoned(&self.entries);
        entries.retain(|e| e.id != id);
    }

    #[doc(hidden)] pub fn clear(&self) {
        lock_unpoisoned(&self.entries).clear();
    }

    #[doc(hidden)] pub fn has_live(&self, is_live: impl Fn(u64, u64) -> bool) -> bool {
        let entries = lock_unpoisoned(&self.entries);
        entries.iter().any(|e| is_live(e.id, e.generation))
    }

    #[doc(hidden)] pub fn prune_and_has_live(&self, is_live: impl Fn(u64, u64) -> bool) -> (bool, u64) {
        let mut entries = lock_unpoisoned(&self.entries);
        let before = entries.len();
        entries.retain(|e| is_live(e.id, e.generation));
        let dropped = (before - entries.len()) as u64;
        (!entries.is_empty(), dropped)
    }

    #[doc(hidden)] pub fn drain_ordered(&self) -> Vec<IngressEntry> {
        let mut entries = lock_unpoisoned(&self.entries);
        let mut out = std::mem::take(&mut *entries);
        rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a.seq < b.seq);
        out
    }

    #[doc(hidden)] pub fn rest(&self) {
        let mut entries = lock_unpoisoned(&self.entries);
        let cap = (entries.len().saturating_mul(2)).max(16);
        if entries.capacity() > cap {
            entries.shrink_to(cap);
        }
    }

    #[doc(hidden)] pub fn approx_bytes(&self) -> usize {
        let entries = lock_unpoisoned(&self.entries);
        std::mem::size_of::<Self>()
            .saturating_add(entries.capacity().saturating_mul(std::mem::size_of::<IngressEntry>()))
    }
}

struct MountedSink {
    window_id: u64,
    queue: Weak<IngressQueue>,
    wake: Weak<crate::live::Wake>,
}

struct CleanupEntry {
    id: u64,
    callback: Box<dyn FnOnce() + Send + 'static>,
}

/// Maximum number of concurrent [`RetainedRegion::on_unmount`](super::RetainedRegion::on_unmount)
/// cleanups permitted on a single mount generation so long-lived mounts cannot grow without bound.
#[doc(hidden)] pub const MAX_CLEANUPS_PER_MOUNT: usize = 256;

#[derive(Default)]
struct HubState {
    phase: MountPhase,
    sink: Option<MountedSink>,
    cleanups: Vec<CleanupEntry>,
    next_cleanup_id: u64,
    #[cfg(debug_assertions)]
    warned_dual_window: bool,
}

#[doc(hidden)] pub struct RegionHub {
    pub id: u64,
    /// Mirror of `state.phase`'s generation (`0`/even = unmounted, odd = live mounted).
    generation: AtomicU64,
    state: Mutex<HubState>,
}

impl RegionHub {
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            id: NEXT_REGION_ID.fetch_add(1, Ordering::Relaxed),
            generation: AtomicU64::new(0),
            state: Mutex::new(HubState::default()),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    #[inline]
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub fn generation_matches(&self, generation: u64) -> bool {
        self.current_generation() == generation
    }

    #[inline]
    #[doc(hidden)] pub fn is_mounted(&self) -> bool {
        self.current_generation() & 1 == 1
    }

    #[doc(hidden)] pub fn live_subscriptions(&self) -> usize {
        let state = lock_unpoisoned(&self.state);
        match state.phase {
            MountPhase::Mounted { .. } => usize::from(state.sink.is_some()) + state.cleanups.len(),
            MountPhase::Unmounted { .. } => 0,
        }
    }

    #[doc(hidden)] pub fn invalidate(&self, pinned_gen: Option<u64>) -> bool {
        let fast = self.generation.load(Ordering::Acquire);
        if fast & 1 == 0 || pinned_gen.is_some_and(|p| p != fast) {
            return false;
        }
        // Follow strict leaf lock order `RegionHub::state -> IngressQueue::entries` so a
        // concurrent `mount` or `disconnect` cannot rebind or purge between check and push.
        let (queue, wake) = {
            let state = lock_unpoisoned(&self.state);
            match state.phase {
                MountPhase::Mounted { generation }
                    if pinned_gen.is_none_or(|p| p == generation) =>
                {
                    let Some(sink) = state.sink.as_ref() else {
                        return false;
                    };
                    let Some(queue) = sink.queue.upgrade() else {
                        return false;
                    };
                    queue.push(self.id, generation);
                    (queue, sink.wake.upgrade())
                }
                _ => return false,
            }
        };
        // Drop `self.state` and the upgraded queue `Arc` before firing the host `Wake`.
        drop(queue);
        if let Some(wake) = wake {
            wake.notify();
        }
        true
    }

    /// Mounts this hub onto `window_id`. Returns `None` without tearing down the existing owner
    /// when this region is already actively mounted in a **different** live window (preventing
    /// cross-window mount ping-pong).
    #[doc(hidden)] pub fn mount(
        &self,
        window_id: u64,
        same_path: bool,
        queue: &Arc<IngressQueue>,
        wake: &Arc<crate::live::Wake>,
    ) -> Option<u64> {
        let mut old_sink: Option<MountedSink> = None;
        let mut old_queue: Option<Arc<IngressQueue>> = None;
        let mut cleanups: Vec<CleanupEntry> = Vec::new();
        let active_gen = {
            let mut state = lock_unpoisoned(&self.state);
            if matches!(state.phase, MountPhase::Mounted { .. })
                && let Some(existing) = state.sink.as_ref()
                && existing.window_id != window_id
                && existing.queue.strong_count() > 0
            {
                #[cfg(debug_assertions)]
                if !state.warned_dual_window {
                    state.warned_dual_window = true;
                    eprintln!(
                        "rune: RetainedRegion #{} is already mounted in another live window; \
                         keeping the first window's mount and rendering normally in the second.",
                        self.id
                    );
                }
                return None;
            }
            let prev_gen = match state.phase {
                MountPhase::Mounted { generation } => Some(generation),
                MountPhase::Unmounted { .. } => None,
            };
            let same_window = state.sink.as_ref().is_some_and(|s| s.window_id == window_id);
            let event = if same_window && same_path {
                MountEvent::MountSamePath
            } else {
                MountEvent::MountNewPath
            };
            let effects = step_mount(&mut state.phase, event);
            if effects.is_empty()
                && let Some(sink) = state.sink.as_mut()
            {
                sink.wake = Arc::downgrade(wake);
            }
            for effect in effects {
                match effect {
                    MountEffect::Disconnect { dead_gen } => {
                        self.generation.store(dead_gen, Ordering::Release);
                        old_sink = state.sink.take();
                        cleanups = std::mem::take(&mut state.cleanups);
                    }
                    MountEffect::AttachSink { generation } => {
                        state.sink = Some(MountedSink {
                            window_id,
                            queue: Arc::downgrade(queue),
                            wake: Arc::downgrade(wake),
                        });
                        #[cfg(debug_assertions)]
                        {
                            state.warned_dual_window = false;
                        }
                        self.generation.store(generation, Ordering::Release);
                    }
                }
            }
            let active_gen = match state.phase {
                MountPhase::Mounted { generation } => Some(generation),
                MountPhase::Unmounted { .. } => None,
            };
            // Strict leaf lock order `RegionHub::state -> IngressQueue::entries`. On a same-window
            // move on the same queue, rebind `(id, from_gen) -> (id, to_gen)` instead of purging so
            // an already-accepted invalidation survives with its `seq` order intact.
            if let Some(sink) = old_sink.as_ref()
                && let Some(upgraded) = sink.queue.upgrade()
            {
                if same_window
                    && Arc::ptr_eq(&upgraded, queue)
                    && let (Some(from_gen), Some(to_gen)) = (prev_gen, active_gen)
                {
                    upgraded.rebind_generation(self.id, from_gen, to_gen);
                } else {
                    upgraded.purge(self.id);
                }
                old_queue = Some(upgraded);
            }
            active_gen
        };
        drop((old_sink, old_queue));
        for entry in cleanups {
            (entry.callback)();
        }
        active_gen
    }

    #[doc(hidden)] pub fn approx_bytes(&self) -> usize {
        let state = lock_unpoisoned(&self.state);
        std::mem::size_of::<Self>()
            .saturating_add(state.cleanups.capacity().saturating_mul(std::mem::size_of::<CleanupEntry>()))
    }

    #[doc(hidden)] pub fn refresh_waker(&self, window_id: u64, wake: &Arc<crate::live::Wake>) {
        let mut state = lock_unpoisoned(&self.state);
        if let Some(sink) = state.sink.as_mut()
            && sink.window_id == window_id
        {
            sink.wake = Arc::downgrade(wake);
        }
    }

    /// Disconnects this mount only if it is currently owned by `window_id` (or unconditionally when
    /// `window_id` is `None`, e.g. on [`RetainedRegion::drop`]). Safe to call repeatedly.
    #[doc(hidden)] pub fn disconnect(&self, window_id: Option<u64>) {
        let mut old_sink: Option<MountedSink> = None;
        let mut old_queue: Option<Arc<IngressQueue>> = None;
        let mut cleanups: Vec<CleanupEntry> = Vec::new();
        {
            let mut state = lock_unpoisoned(&self.state);
            if let Some(wid) = window_id
                && state.sink.as_ref().is_some_and(|s| s.window_id != wid)
            {
                return;
            }
            let effects = step_mount(&mut state.phase, MountEvent::Unmount);
            for effect in effects {
                if let MountEffect::Disconnect { dead_gen } = effect {
                    self.generation.store(dead_gen, Ordering::Release);
                    old_sink = state.sink.take();
                    cleanups = std::mem::take(&mut state.cleanups);
                }
            }
            if let Some(sink) = old_sink.as_ref()
                && let Some(queue) = sink.queue.upgrade()
            {
                queue.purge(self.id);
                old_queue = Some(queue);
            }
        }
        drop((old_sink, old_queue));
        for entry in cleanups {
            (entry.callback)();
        }
    }

    #[doc(hidden)] pub fn add_cleanup(
        self: &Arc<Self>,
        cleanup: Box<dyn FnOnce() + Send + 'static>,
    ) -> Option<RegionSubscription> {
        let mut rejected = None;
        let sub = {
            let mut state = lock_unpoisoned(&self.state);
            match state.phase {
                MountPhase::Mounted { generation }
                    if state.cleanups.len() < MAX_CLEANUPS_PER_MOUNT =>
                {
                    state.next_cleanup_id = state.next_cleanup_id.wrapping_add(1).max(1);
                    let cleanup_id = state.next_cleanup_id;
                    state.cleanups.push(CleanupEntry { id: cleanup_id, callback: cleanup });
                    Some(RegionSubscription {
                        hub: Arc::downgrade(self),
                        generation,
                        cleanup_id,
                    })
                }
                _ => {
                    rejected = Some(cleanup);
                    None
                }
            }
        };
        drop(rejected);
        sub
    }

    #[doc(hidden)] pub fn cancel_cleanup(&self, generation: u64, cleanup_id: u64) -> bool {
        let removed = {
            let mut state = lock_unpoisoned(&self.state);
            if !matches!(state.phase, MountPhase::Mounted { generation: g } if g == generation) {
                return false;
            }
            let item = state
                .cleanups
                .iter()
                .position(|c| c.id == cleanup_id)
                .map(|idx| state.cleanups.swap_remove(idx));
            let cap = (state.cleanups.len().saturating_mul(2)).max(8);
            if state.cleanups.capacity() > cap {
                state.cleanups.shrink_to(cap);
            }
            item
        };
        let found = removed.is_some();
        drop(removed);
        found
    }

    #[doc(hidden)] pub fn has_cleanup(&self, generation: u64, cleanup_id: u64) -> bool {
        let state = lock_unpoisoned(&self.state);
        matches!(state.phase, MountPhase::Mounted { generation: g } if g == generation)
            && state.cleanups.iter().any(|c| c.id == cleanup_id)
    }
}
