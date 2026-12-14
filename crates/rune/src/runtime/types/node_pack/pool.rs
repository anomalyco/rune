//! Thread-local recycled `Box<NodeExtra>` pool and zero-`Rc` retired-path byte scratch for
//! [`super::NodeColdSlot`] and [`super::NodePath`].

use std::cell::{Cell, RefCell};

use super::{NodeColdSlot, NodeExtra, NodePath, NodeText};

/// Maximum unmounted path records buffered in the flat byte scratch before falling back to a full
/// `retain` sweep on mass teardown (holds plain bytes + `Rc` data addresses, zero `Rc` refs).
const MAX_RETIRED_PATHS: usize = 2048;
const MAX_RETIRED_BYTES: usize = 64 << 10;

/// Maximum empty `Box<NodeExtra>` allocations retained in the thread-local recycle pool
/// (~5 MiB on 64-bit at `40 B` per box, covering 50k-row × 2-text-leaf rebuilds = 100k text nodes
/// with zero `malloc` / `free` syscalls; drained to `0 B` on idle `rest()`).
const MAX_EXTRA_POOL_LEN: usize = 131_072;

/// Flat byte scratch for paths retired during commit-time `old_nodes` teardown. Stores copied
/// UTF-8 bytes + `Rc` data addresses with zero `Rc<str>` / `Weak<str>` retention so unmounted
/// `NodePath`s always drop immediately to `strong_count == 1`.
pub(in crate::runtime) struct RetiredPathBatch {
    bytes: Vec<u8>,
    spans: Vec<(u32, u32, usize)>,
    pub(in crate::runtime) overflowed: bool,
}

impl RetiredPathBatch {
    #[inline]
    pub(in crate::runtime) fn len(&self) -> usize {
        self.spans.len()
    }

    #[inline]
    pub(in crate::runtime) fn iter(&self) -> impl Iterator<Item = (&str, usize)> {
        self.spans.iter().filter_map(|&(start, end, addr)| {
            let s = std::str::from_utf8(self.bytes.get(start as usize..end as usize)?).ok()?;
            Some((s, addr))
        })
    }
}

struct RetiredPathScratch {
    bytes: Vec<u8>,
    spans: Vec<(u32, u32, usize)>,
    overflowed: bool,
    lease: procwatch::Lease,
}

impl RetiredPathScratch {
    const fn new() -> Self {
        Self {
            bytes: Vec::new(),
            spans: Vec::new(),
            overflowed: false,
            lease: procwatch::Lease::empty(&super::super::tree_state::NODES_GAUGE),
        }
    }

    #[inline]
    fn retained_bytes(&self) -> usize {
        self.bytes
            .capacity()
            .saturating_add(self.spans.capacity().saturating_mul(size_of::<(u32, u32, usize)>()))
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.retained_bytes());
        }
    }
}

struct NodeExtraPool {
    #[allow(clippy::vec_box)]
    boxes: Vec<Box<NodeExtra>>,
    lease: procwatch::Lease,
}

impl NodeExtraPool {
    const fn new() -> Self {
        Self {
            boxes: Vec::new(),
            lease: procwatch::Lease::empty(&super::super::tree_state::NODES_GAUGE),
        }
    }

    #[inline]
    fn retained_bytes(&self) -> usize {
        self.boxes
            .len()
            .saturating_mul(size_of::<NodeExtra>())
            .saturating_add(self.boxes.capacity().saturating_mul(size_of::<Box<NodeExtra>>()))
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.retained_bytes());
        }
    }
}

thread_local! {
    static RETIRED_PATHS: RefCell<RetiredPathScratch> = const {
        RefCell::new(RetiredPathScratch::new())
    };
    static SUPPRESS_RETIRED_PATHS: Cell<u32> = const { Cell::new(0) };
    static EXTRA_POOL: RefCell<NodeExtraPool> = const { RefCell::new(NodeExtraPool::new()) };
    static POST_REST_POOL_TARGET: Cell<Option<usize>> = const { Cell::new(None) };
    static REST_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
    #[cfg(test)]
    static EXTRA_POOL_HITS: Cell<u64> = const { Cell::new(0) };
    #[cfg(test)]
    static EXTRA_POOL_MISSES: Cell<u64> = const { Cell::new(0) };
}

fn on_thread_rest_extra_pool() {
    POST_REST_POOL_TARGET.try_with(|c| c.set(None)).ok();
    NodePath::clear_retired();
    NodeColdSlot::clear_extra_pool();
}

fn on_thread_trim_extra_pool() {
    let target = POST_REST_POOL_TARGET.try_with(Cell::take).ok().flatten();
    match target {
        Some(0) => {
            NodePath::clear_retired();
            NodeColdSlot::clear_extra_pool();
        }
        Some(keep) => NodeColdSlot::trim_extra_pool(keep),
        None => NodeColdSlot::trim_extra_pool(64),
    }
}

#[inline]
fn ensure_rest_hooks_registered() {
    let already = REST_HOOKS_REGISTERED
        .try_with(|c| {
            if c.get() {
                true
            } else {
                c.set(true);
                false
            }
        })
        .unwrap_or(true);
    if !already {
        crate::runtime::rest::register_thread_rest_hook(on_thread_rest_extra_pool);
        crate::runtime::rest::register_thread_trim_hook(on_thread_trim_extra_pool);
    }
}

#[cold]
#[inline(never)]
pub(super) fn record_retired_path(path: &str, addr: usize) {
    if SUPPRESS_RETIRED_PATHS.try_with(Cell::get).unwrap_or(1) != 0 {
        return;
    }
    RETIRED_PATHS
        .try_with(|cell| {
            if let Ok(mut state) = cell.try_borrow_mut()
                && !state.overflowed
            {
                let start = state.bytes.len();
                let end = start.saturating_add(path.len());
                if state.spans.len() < MAX_RETIRED_PATHS
                    && end <= MAX_RETIRED_BYTES
                    && u32::try_from(end).is_ok()
                {
                    let cap_before = (state.bytes.capacity(), state.spans.capacity());
                    state.bytes.extend_from_slice(path.as_bytes());
                    state.spans.push((start as u32, end as u32, addr));
                    if (state.bytes.capacity(), state.spans.capacity()) != cap_before {
                        state.sync_gauge();
                    }
                } else {
                    state.bytes.clear();
                    state.spans.clear();
                    state.overflowed = true;
                }
            }
        })
        .ok();
}

#[inline]
fn pop_extra_box() -> Option<Box<NodeExtra>> {
    EXTRA_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let boxed = pool.boxes.pop()?;
            pool.sync_gauge();
            Some(boxed)
        })
        .ok()
        .flatten()
}

#[inline]
pub(super) fn alloc_extra_box(
    text: Option<NodeText>,
    cold: crate::cold::Cold<super::super::NodeCold>,
) -> Box<NodeExtra> {
    if let Some(mut boxed) = pop_extra_box() {
        #[cfg(test)]
        EXTRA_POOL_HITS.try_with(|c| c.set(c.get().wrapping_add(1))).ok();
        boxed.text = text;
        boxed.cold = cold;
        boxed
    } else {
        #[cfg(test)]
        EXTRA_POOL_MISSES.try_with(|c| c.set(c.get().wrapping_add(1))).ok();
        Box::new(NodeExtra { text, cold })
    }
}

#[inline]
pub(super) fn recycle_extra_box(boxed: Box<NodeExtra>) {
    ensure_rest_hooks_registered();
    EXTRA_POOL
        .try_with(|cell| {
            if let Ok(mut pool) = cell.try_borrow_mut()
                && pool.boxes.len() < MAX_EXTRA_POOL_LEN
            {
                pool.boxes.push(boxed);
                pool.sync_gauge();
            }
        })
        .ok();
}

impl NodePath {
    /// Runs `f` with retired-path recording suppressed so `path_ids` removals never re-enqueue
    /// keys being pruned.
    pub(in crate::runtime) fn without_retired_tracking<R>(f: impl FnOnce() -> R) -> R {
        struct Guard;
        impl Drop for Guard {
            #[inline]
            fn drop(&mut self) {
                SUPPRESS_RETIRED_PATHS
                    .try_with(|c| c.set(c.get().saturating_sub(1)))
                    .ok();
            }
        }
        SUPPRESS_RETIRED_PATHS
            .try_with(|c| c.set(c.get().saturating_add(1)))
            .ok();
        let _guard = Guard;
        f()
    }

    /// Drains the flat retired-path byte scratch into an owned batch (zero `Rc` refs).
    pub(in crate::runtime) fn take_retired() -> RetiredPathBatch {
        RETIRED_PATHS
            .try_with(|cell| {
                cell.try_borrow_mut().map_or(
                    RetiredPathBatch { bytes: Vec::new(), spans: Vec::new(), overflowed: true },
                    |mut s| {
                        let batch = RetiredPathBatch {
                            bytes: std::mem::take(&mut s.bytes),
                            spans: std::mem::take(&mut s.spans),
                            overflowed: std::mem::take(&mut s.overflowed),
                        };
                        s.sync_gauge();
                        batch
                    },
                )
            })
            .unwrap_or(RetiredPathBatch { bytes: Vec::new(), spans: Vec::new(), overflowed: true })
    }

    /// Returns a drained `RetiredPathBatch`'s empty backing buffers to the scratch so steady
    /// commits avoid re-allocating its byte and span `Vec`s while capping retained capacity.
    pub(in crate::runtime) fn recycle_retired_batch(mut batch: RetiredPathBatch) {
        batch.bytes.clear();
        batch.spans.clear();
        if batch.bytes.capacity() > MAX_RETIRED_BYTES || batch.spans.capacity() > MAX_RETIRED_PATHS {
            return;
        }
        RETIRED_PATHS
            .try_with(|cell| {
                if let Ok(mut s) = cell.try_borrow_mut()
                    && s.bytes.is_empty()
                    && s.spans.is_empty()
                    && batch.bytes.capacity() >= s.bytes.capacity()
                {
                    s.bytes = batch.bytes;
                    s.spans = batch.spans;
                    s.sync_gauge();
                }
            })
            .ok();
    }

    /// Releases the thread-local retired-path byte buffer on idle `rest()` / `release_hidden()`.
    pub(in crate::runtime) fn clear_retired() {
        RETIRED_PATHS
            .try_with(|cell| {
                if let Ok(mut s) = cell.try_borrow_mut() {
                    s.bytes = Vec::new();
                    s.spans = Vec::new();
                    s.overflowed = false;
                    s.sync_gauge();
                }
            })
            .ok();
    }
}

impl NodeColdSlot {
    /// Refreshes the thread-local `Box<NodeExtra>` pool's `rune.runtime.nodes` heap lease.
    #[inline]
    pub(in crate::runtime) fn sync_extra_pool_gauge() {
        if !procwatch::gauges_enabled() {
            return;
        }
        EXTRA_POOL
            .try_with(|cell| {
                if let Ok(mut pool) = cell.try_borrow_mut() {
                    pool.sync_gauge();
                }
            })
            .ok();
    }

    /// Trims excess pooled `Box<NodeExtra>` allocations on active `trim_unused`, keeping at most
    /// `max_keep` warm boxes and syncing `rune.runtime.nodes`.
    pub(in crate::runtime) fn trim_extra_pool(max_keep: usize) {
        let keep = max_keep.min(MAX_EXTRA_POOL_LEN);
        EXTRA_POOL
            .try_with(|cell| {
                if let Ok(mut pool) = cell.try_borrow_mut() {
                    if pool.boxes.len() > keep {
                        pool.boxes.truncate(keep);
                    }
                    let cap_limit = keep.saturating_mul(2);
                    if pool.boxes.capacity() > cap_limit {
                        pool.boxes.shrink_to(keep);
                    }
                    pool.sync_gauge();
                }
            })
            .ok();
    }

    /// Arms the post-`commit.rest()` / post-`commit.trim_unused()` thread hook so boxes recycled
    /// when `memo` / `parked` snapshots drop are also cleared or trimmed at the end of rest/trim.
    #[inline]
    pub(in crate::runtime) fn arm_post_rest_pool_target(keep: usize) {
        ensure_rest_hooks_registered();
        POST_REST_POOL_TARGET.try_with(|c| c.set(Some(keep))).ok();
    }

    /// Releases every pooled `Box<NodeExtra>` and its backing `Vec` on idle `rest()` /
    /// `release_hidden()` / zero-commit trim, returning the pool's heap lease to `0`.
    pub(in crate::runtime) fn clear_extra_pool() {
        EXTRA_POOL
            .try_with(|cell| {
                if let Ok(mut pool) = cell.try_borrow_mut() {
                    pool.boxes = Vec::new();
                    pool.sync_gauge();
                }
            })
            .ok();
    }

    #[cfg(test)]
    pub(in crate::runtime) fn extra_pool_len() -> usize {
        EXTRA_POOL
            .try_with(|cell| cell.try_borrow().map_or(0, |p| p.boxes.len()))
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(in crate::runtime) fn extra_pool_bytes() -> usize {
        EXTRA_POOL
            .try_with(|cell| cell.try_borrow().map_or(0, |p| p.retained_bytes()))
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(in crate::runtime) fn extra_pool_gauge_bytes() -> usize {
        EXTRA_POOL
            .try_with(|cell| cell.try_borrow().map_or(0, |p| p.lease.bytes()))
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(in crate::runtime) fn extra_pool_stats() -> (u64, u64) {
        let hits = EXTRA_POOL_HITS.try_with(Cell::get).unwrap_or(0);
        let misses = EXTRA_POOL_MISSES.try_with(Cell::get).unwrap_or(0);
        (hits, misses)
    }

    #[cfg(test)]
    pub(in crate::runtime) fn reset_extra_pool_stats() {
        EXTRA_POOL_HITS.try_with(|c| c.set(0)).ok();
        EXTRA_POOL_MISSES.try_with(|c| c.set(0)).ok();
    }
}