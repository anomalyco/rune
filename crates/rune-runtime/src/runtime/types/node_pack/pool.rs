use std::cell::{Cell, RefCell};
use super::{NodeColdSlot, NodeExtra, NodePath, NodeText};

const MAX_EXTRA_POOL_LEN: usize = 131_072;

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

rune_core::tls::thread_local! {
    static EXTRA_POOL: RefCell<NodeExtraPool> = const { RefCell::new(NodeExtraPool::new()) };
    static POST_REST_POOL_TARGET: Cell<Option<usize>> = const { Cell::new(None) };
    static REST_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
    #[cfg(any(test, feature = "test-helpers"))]
    static EXTRA_POOL_HITS: Cell<u64> = const { Cell::new(0) };
    #[cfg(any(test, feature = "test-helpers"))]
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
#[doc(hidden)] pub fn alloc_extra_box(
    text: Option<NodeText>,
    cold: crate::cold::Cold<super::super::NodeCold>,
) -> Box<NodeExtra> {
    if let Some(mut boxed) = pop_extra_box() {
        #[cfg(any(test, feature = "test-helpers"))]
        EXTRA_POOL_HITS.try_with(|c| c.set(c.get().wrapping_add(1))).ok();
        boxed.text = text;
        boxed.cold = cold;
        boxed
    } else {
        #[cfg(any(test, feature = "test-helpers"))]
        EXTRA_POOL_MISSES.try_with(|c| c.set(c.get().wrapping_add(1))).ok();
        Box::new(NodeExtra { text, cold })
    }
}

#[inline]
#[doc(hidden)] pub fn recycle_extra_box(boxed: Box<NodeExtra>) {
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


impl NodeColdSlot {
    /// Refreshes the thread-local `Box<NodeExtra>` pool's `rune.runtime.nodes` heap lease.
    #[inline]
    #[doc(hidden)] pub fn sync_extra_pool_gauge() {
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
    #[doc(hidden)] pub fn trim_extra_pool(max_keep: usize) {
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
    #[doc(hidden)] pub fn arm_post_rest_pool_target(keep: usize) {
        ensure_rest_hooks_registered();
        POST_REST_POOL_TARGET.try_with(|c| c.set(Some(keep))).ok();
    }

    /// Releases every pooled `Box<NodeExtra>` and its backing `Vec` on idle `rest()` /
    /// `release_hidden()` / zero-commit trim, returning the pool's heap lease to `0`.
    #[doc(hidden)] pub fn clear_extra_pool() {
        EXTRA_POOL
            .try_with(|cell| {
                if let Ok(mut pool) = cell.try_borrow_mut() {
                    pool.boxes = Vec::new();
                    pool.sync_gauge();
                }
            })
            .ok();
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn extra_pool_len() -> usize {
        EXTRA_POOL
            .try_with(|cell| cell.try_borrow().map_or(0, |p| p.boxes.len()))
            .unwrap_or(0)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn extra_pool_bytes() -> usize {
        EXTRA_POOL
            .try_with(|cell| cell.try_borrow().map_or(0, |p| p.retained_bytes()))
            .unwrap_or(0)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn extra_pool_gauge_bytes() -> usize {
        EXTRA_POOL
            .try_with(|cell| cell.try_borrow().map_or(0, |p| p.lease.bytes()))
            .unwrap_or(0)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn extra_pool_stats() -> (u64, u64) {
        let hits = EXTRA_POOL_HITS.try_with(Cell::get).unwrap_or(0);
        let misses = EXTRA_POOL_MISSES.try_with(Cell::get).unwrap_or(0);
        (hits, misses)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn reset_extra_pool_stats() {
        EXTRA_POOL_HITS.try_with(|c| c.set(0)).ok();
        EXTRA_POOL_MISSES.try_with(|c| c.set(0)).ok();
    }
}