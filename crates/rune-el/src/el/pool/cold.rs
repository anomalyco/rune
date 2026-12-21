//! Outlined `#[cold] #[inline(never)]` helpers for `pool`:
//! retained-byte calculation and gauge sync, debug state-bit verification, oversized
//! (`cap > 256`) child-buffer acquire/park/eviction, pooled child-buffer growth, outer bucket
//! metadata updates on reallocation, periodic trim, idle drain, and test/helper pool diagnostics.

#![forbid(unsafe_code)]

#[cfg(any(test, feature = "test-helpers"))]
use std::cell::Cell;
use std::rc::Rc;

use crate::el::{El, Handlers, TextSpec};

#[cfg(any(test, feature = "test-helpers"))]
use super::{
    CHILDREN_POOL_HITS, CHILDREN_POOL_MISSES, EXACT_STR_POOL_HITS, EXACT_STR_POOL_MISSES,
    HANDLERS_POOL_HITS, HANDLERS_POOL_MISSES, LARGE_CHILDREN_POOL_HITS, LARGE_CHILDREN_POOL_MISSES,
    PoolStats, TEXT_SPEC_POOL_HITS, TEXT_SPEC_POOL_MISSES, bump_stat,
};
#[cfg(debug_assertions)]
use super::{MAX_EXACT_STR_POOL_BYTES, MAX_TEXT_SPEC_POOL_LEN};
use super::{
    BUCKET_CAPS, EL_POOL, EXACT_STR_SLOT_BYTES, ElPool, FULL_CHILDREN, FULL_EXACT_STRS,
    FULL_TEXT_SPECS, HANDLERS_RC_BYTES, HAS_CHILDREN, HAS_EXACT_STRS, HAS_HANDLERS,
    HAS_LARGE_CHILDREN, HAS_TEXT_SPECS, MAX_CHILDREN_CAP, MAX_CHILDREN_POOL_BYTES,
    MAX_EXACT_STR_BUF_LEN, MAX_LARGE_CHILDREN_POOL_BYTES, MAX_LARGE_CHILDREN_SLOTS,
    TEXT_SPEC_RC_BYTES, TRIM_KEEP_CHILDREN_PER_BUCKET, TRIM_KEEP_HANDLERS,
    TRIM_KEEP_STR_BUFS_PER_LEN, TRIM_KEEP_TEXT_SPECS, recycle, state_bits,
};

#[cold]
#[inline(never)]
pub(super) fn update_bucket_meta(bucket_meta_bytes: &mut usize, old_cap: usize, new_cap: usize, elem: usize) {
    *bucket_meta_bytes = bucket_meta_bytes
        .saturating_sub(old_cap.saturating_mul(elem))
        .saturating_add(new_cap.saturating_mul(elem));
}

impl ElPool {
    #[cold]
    #[inline(never)]
    pub(super) fn retained_bytes(&self) -> usize {
        let vec_meta = |caps: usize, elem: usize| caps.saturating_mul(elem);
        let text_b = self
            .text_specs
            .len()
            .saturating_mul(TEXT_SPEC_RC_BYTES)
            .saturating_add(vec_meta(
                self.text_specs.capacity(),
                std::mem::size_of::<Rc<TextSpec>>(),
            ));
        let hand_b = self
            .handlers
            .len()
            .saturating_mul(HANDLERS_RC_BYTES)
            .saturating_add(vec_meta(
                self.handlers.capacity(),
                std::mem::size_of::<Rc<Handlers>>(),
            ));
        self.children_buf_bytes
            .saturating_add(self.bucket_meta_bytes)
            .saturating_add(self.large_children_buf_bytes)
            .saturating_add(text_b)
            .saturating_add(hand_b)
            .saturating_add(self.exact_str_buf_bytes)
            .saturating_add(recycle::scratch_bytes())
    }

    #[cold]
    #[inline(never)]
    pub(super) fn sync_gauge_cold(&mut self) {
        self.lease.set(self.retained_bytes());
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[cold]
    #[inline(never)]
    fn recomputed_retained_bytes(&self) -> usize {
        let vec_meta = |caps: usize, elem: usize| caps.saturating_mul(elem);
        let bucket_vec: usize = self
            .children
            .iter()
            .map(|b| vec_meta(b.capacity(), std::mem::size_of::<Vec<El>>()))
            .fold(0, usize::saturating_add);
        let str_vec: usize = self
            .exact_str_bufs
            .iter()
            .map(|b| vec_meta(b.capacity(), EXACT_STR_SLOT_BYTES))
            .fold(0, usize::saturating_add);
        let text_b = self
            .text_specs
            .len()
            .saturating_mul(TEXT_SPEC_RC_BYTES)
            .saturating_add(vec_meta(
                self.text_specs.capacity(),
                std::mem::size_of::<Rc<TextSpec>>(),
            ));
        let hand_b = self
            .handlers
            .len()
            .saturating_mul(HANDLERS_RC_BYTES)
            .saturating_add(vec_meta(
                self.handlers.capacity(),
                std::mem::size_of::<Rc<Handlers>>(),
            ));
        self.children_buf_bytes
            .saturating_add(bucket_vec)
            .saturating_add(self.large_children_buf_bytes)
            .saturating_add(text_b)
            .saturating_add(hand_b)
            .saturating_add(self.exact_str_buf_bytes)
            .saturating_add(str_vec)
            .saturating_add(recycle::scratch_bytes())
    }

    #[inline(always)]
    fn set_state_bit(&mut self, mask: u8, on: bool) {
        if on {
            self.state_bits |= mask;
        } else {
            self.state_bits &= !mask;
        }
    }

    #[cfg(debug_assertions)]
    #[cold]
    #[inline(never)]
    pub(super) fn debug_assert_state_bits(&self) {
        let b = self.state_bits;
        debug_assert_eq!(b & HAS_CHILDREN != 0, self.children_buf_bytes != 0);
        debug_assert_eq!(
            b & FULL_CHILDREN != 0,
            self.children_buf_bytes.saturating_add(std::mem::size_of::<El>())
                > MAX_CHILDREN_POOL_BYTES,
        );
        debug_assert_eq!(b & HAS_LARGE_CHILDREN != 0, self.large_children_buf_bytes != 0);
        debug_assert_eq!(b & HAS_TEXT_SPECS != 0, !self.text_specs.is_empty());
        debug_assert_eq!(
            b & FULL_TEXT_SPECS != 0,
            self.text_specs.len() >= MAX_TEXT_SPEC_POOL_LEN,
        );
        debug_assert_eq!(b & HAS_HANDLERS != 0, !self.handlers.is_empty());
        debug_assert_eq!(b & HAS_EXACT_STRS != 0, self.exact_str_count != 0);
        let str_used = self
            .exact_str_buf_bytes
            .saturating_add(self.exact_str_count.saturating_mul(EXACT_STR_SLOT_BYTES));
        if str_used.saturating_add(1 + EXACT_STR_SLOT_BYTES) > MAX_EXACT_STR_POOL_BYTES {
            debug_assert_ne!(b & FULL_EXACT_STRS, 0);
        } else if str_used.saturating_add(MAX_EXACT_STR_BUF_LEN + EXACT_STR_SLOT_BYTES)
            <= MAX_EXACT_STR_POOL_BYTES
        {
            debug_assert_eq!(b & FULL_EXACT_STRS, 0);
        }
    }

    #[inline]
    fn pop_large_children_no_sync(&mut self, min_cap: usize) -> Option<Vec<El>> {
        let max_cap = min_cap.saturating_mul(4);
        let mut best: Option<(usize, usize)> = None;
        for (i, slot) in self.large_children.iter().enumerate() {
            if let Some(v) = slot {
                let cap = v.capacity();
                if cap >= min_cap && cap <= max_cap && best.is_none_or(|(_, bc)| cap < bc) {
                    best = Some((i, cap));
                }
            }
        }
        let (idx, cap) = best?;
        let v = self.large_children[idx].take()?;
        let buf_bytes = cap.saturating_mul(std::mem::size_of::<El>());
        self.large_children_buf_bytes = self.large_children_buf_bytes.saturating_sub(buf_bytes);
        if self.large_children_buf_bytes == 0 {
            self.state_bits &= !HAS_LARGE_CHILDREN;
        }
        Some(v)
    }

    #[cold]
    #[inline(never)]
    fn pop_large_children(&mut self, min_cap: usize) -> Option<Vec<El>> {
        let v = self.pop_large_children_no_sync(min_cap)?;
        self.sync_state_bits();
        self.sync_gauge();
        Some(v)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn park_large_children_no_sync(&mut self, children: Vec<El>) -> Option<Vec<El>> {
        debug_assert!(children.is_empty());
        let cap = children.capacity();
        let buf_bytes = cap.saturating_mul(std::mem::size_of::<El>());
        if buf_bytes > MAX_LARGE_CHILDREN_POOL_BYTES {
            return Some(children);
        }
        if self.large_children_buf_bytes.saturating_add(buf_bytes) <= MAX_LARGE_CHILDREN_POOL_BYTES
        {
            for slot in &mut self.large_children {
                if slot.is_none() {
                    *slot = Some(children);
                    self.large_children_buf_bytes =
                        self.large_children_buf_bytes.saturating_add(buf_bytes);
                    self.state_bits |= HAS_LARGE_CHILDREN;
                    return None;
                }
            }
        }
        // Replace the smallest existing slot only if the incoming buffer is strictly larger and
        // fits within the 4 MiB budget after eviction.
        let mut evict: Option<(usize, usize)> = None;
        for (i, slot) in self.large_children.iter().enumerate() {
            if let Some(v) = slot {
                let existing_cap = v.capacity();
                let existing_bytes = existing_cap.saturating_mul(std::mem::size_of::<El>());
                if existing_cap < cap
                    && self
                        .large_children_buf_bytes
                        .saturating_sub(existing_bytes)
                        .saturating_add(buf_bytes)
                        <= MAX_LARGE_CHILDREN_POOL_BYTES
                    && evict.is_none_or(|(_, bc)| existing_cap < bc)
                {
                    evict = Some((i, existing_cap));
                }
            }
        }
        if let Some((idx, existing_cap)) = evict {
            let existing_bytes = existing_cap.saturating_mul(std::mem::size_of::<El>());
            let old = self.large_children[idx].replace(children);
            self.large_children_buf_bytes = self
                .large_children_buf_bytes
                .saturating_sub(existing_bytes)
                .saturating_add(buf_bytes);
            self.state_bits |= HAS_LARGE_CHILDREN;
            return old;
        }
        Some(children)
    }
}

#[cold]
#[inline(never)]
pub(super) fn take_large_children(min_cap: usize) -> Vec<El> {
    if min_cap.saturating_mul(std::mem::size_of::<El>()) > MAX_LARGE_CHILDREN_POOL_BYTES {
        return Vec::new();
    }
    let popped = if state_bits() & HAS_LARGE_CHILDREN != 0 {
        EL_POOL
            .try_with(|cell| cell.try_borrow_mut().ok()?.pop_large_children(min_cap))
            .ok()
            .flatten()
    } else {
        None
    };
    #[cfg(any(test, feature = "test-helpers"))]
    if popped.is_some() {
        bump_stat(&CHILDREN_POOL_HITS);
        bump_stat(&LARGE_CHILDREN_POOL_HITS);
    } else {
        bump_stat(&LARGE_CHILDREN_POOL_MISSES);
    }
    popped.unwrap_or_default()
}

/// Grows a non-empty `children` buffer to at least `needed` elements using a larger recycled
/// buffer from `EL_POOL` when available, parking the emptied old buffer back into `EL_POOL` in
/// the same TLS borrow (dropping any rejected buffer strictly outside the borrow). Leaves
/// `children` untouched (with no allocation) on a pool miss.
#[cold]
#[inline(never)]
pub(super) fn grow_children_pooled(children: &mut Vec<El>, needed: usize) {
    let is_large = needed > MAX_CHILDREN_CAP;
    if is_large
        && needed.saturating_mul(std::mem::size_of::<El>()) > MAX_LARGE_CHILDREN_POOL_BYTES
    {
        return;
    }
    let mask = if is_large {
        HAS_LARGE_CHILDREN
    } else {
        HAS_CHILDREN
    };
    if state_bits() & mask == 0 {
        return;
    }
    let outcome = EL_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let mut new_buf = if is_large {
                pool.pop_large_children_no_sync(needed)?
            } else {
                pool.pop_children_no_sync(needed)?
            };
            debug_assert!(
                new_buf.is_empty() && new_buf.capacity() >= needed && needed >= children.len()
            );
            new_buf.append(children);
            let old = std::mem::replace(children, new_buf);
            let rejected = pool.park_any_children_no_sync(old);
            pool.sync_state_bits();
            pool.sync_gauge();
            Some(rejected)
        })
        .ok()
        .flatten();
    #[cfg(any(test, feature = "test-helpers"))]
    match (is_large, outcome.is_some()) {
        (false, true) => bump_stat(&CHILDREN_POOL_HITS),
        (false, false) => bump_stat(&CHILDREN_POOL_MISSES),
        (true, true) => {
            bump_stat(&CHILDREN_POOL_HITS);
            bump_stat(&LARGE_CHILDREN_POOL_HITS);
        }
        (true, false) => bump_stat(&LARGE_CHILDREN_POOL_MISSES),
    }
    drop(outcome);
}

#[cold]
#[inline(never)]
pub(super) fn trim_pool() {
    recycle::clear_scratch();
    let drained = EL_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let p = &mut *pool;
            fn trim_vec<T>(v: &mut Vec<T>, keep: usize) -> Vec<T> {
                let excess = if v.len() > keep {
                    v.split_off(keep)
                } else {
                    Vec::new()
                };
                if v.capacity() > keep * 2 {
                    v.shrink_to(keep);
                }
                excess
            }
            let (mut drop_children, mut released_bytes) = (Vec::new(), 0usize);
            for bucket in &mut p.children {
                let old_cap = bucket.capacity();
                let excess = trim_vec(bucket, TRIM_KEEP_CHILDREN_PER_BUCKET);
                let new_cap = bucket.capacity();
                if new_cap != old_cap {
                    update_bucket_meta(
                        &mut p.bucket_meta_bytes,
                        old_cap,
                        new_cap,
                        std::mem::size_of::<Vec<El>>(),
                    );
                }
                if !excess.is_empty() {
                    released_bytes = excess.iter().fold(released_bytes, |acc, v| {
                        acc.saturating_add(v.capacity().saturating_mul(std::mem::size_of::<El>()))
                    });
                    drop_children.push(excess);
                }
            }
            p.children_buf_bytes = p.children_buf_bytes.saturating_sub(released_bytes);
            let drop_large = std::mem::replace(
                &mut p.large_children,
                [const { None }; MAX_LARGE_CHILDREN_SLOTS],
            );
            p.large_children_buf_bytes = 0;
            let drop_text = trim_vec(&mut p.text_specs, TRIM_KEEP_TEXT_SPECS);
            let drop_handlers = trim_vec(&mut p.handlers, TRIM_KEEP_HANDLERS);
            let (mut drop_str_bufs, mut released_str_bytes, mut released_str_count) =
                (Vec::new(), 0usize, 0usize);
            for bucket in &mut p.exact_str_bufs {
                let old_cap = bucket.capacity();
                let excess = trim_vec(bucket, TRIM_KEEP_STR_BUFS_PER_LEN);
                let new_cap = bucket.capacity();
                if new_cap != old_cap {
                    update_bucket_meta(
                        &mut p.bucket_meta_bytes,
                        old_cap,
                        new_cap,
                        EXACT_STR_SLOT_BYTES,
                    );
                }
                if !excess.is_empty() {
                    released_str_count = released_str_count.saturating_add(excess.len());
                    released_str_bytes = excess.iter().fold(released_str_bytes, |acc, v| {
                        acc.saturating_add(v.capacity())
                    });
                    drop_str_bufs.push(excess);
                }
            }
            p.exact_str_buf_bytes = p.exact_str_buf_bytes.saturating_sub(released_str_bytes);
            p.exact_str_count = p.exact_str_count.saturating_sub(released_str_count);
            p.set_state_bit(HAS_CHILDREN, p.children_buf_bytes != 0);
            p.set_state_bit(
                FULL_CHILDREN,
                p.children_buf_bytes.saturating_add(std::mem::size_of::<El>())
                    > MAX_CHILDREN_POOL_BYTES,
            );
            p.set_state_bit(HAS_LARGE_CHILDREN, false);
            p.set_state_bit(HAS_TEXT_SPECS, !p.text_specs.is_empty());
            p.set_state_bit(FULL_TEXT_SPECS, false);
            p.set_state_bit(HAS_HANDLERS, !p.handlers.is_empty());
            p.set_state_bit(HAS_EXACT_STRS, p.exact_str_count != 0);
            p.set_state_bit(FULL_EXACT_STRS, false);
            p.sync_state_bits();
            p.sync_gauge();
            Some((
                drop_children,
                drop_large,
                drop_text,
                drop_handlers,
                drop_str_bufs,
            ))
        })
        .ok()
        .flatten();
    drop(drained);
}

#[cold]
#[inline(never)]
pub(super) fn clear_pool() {
    recycle::clear_scratch();
    let drained = EL_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let p = &mut *pool;
            let children = std::mem::replace(&mut p.children, [const { Vec::new() }; BUCKET_CAPS.len()]);
            p.children_buf_bytes = 0;
            let large_children = std::mem::replace(
                &mut p.large_children,
                [const { None }; MAX_LARGE_CHILDREN_SLOTS],
            );
            p.large_children_buf_bytes = 0;
            let text_specs = std::mem::take(&mut p.text_specs);
            let handlers = std::mem::take(&mut p.handlers);
            let exact_str_bufs = std::mem::replace(
                &mut p.exact_str_bufs,
                [const { Vec::new() }; MAX_EXACT_STR_BUF_LEN],
            );
            p.exact_str_buf_bytes = 0;
            p.exact_str_count = 0;
            p.bucket_meta_bytes = 0;
            p.state_bits = 0;
            p.sync_state_bits();
            p.sync_gauge();
            Some((
                children,
                large_children,
                text_specs,
                handlers,
                exact_str_bufs,
            ))
        })
        .ok()
        .flatten();
    drop(drained);
}

#[cfg(any(test, feature = "test-helpers"))]
#[cold]
#[inline(never)]
pub(super) fn pool_stats() -> PoolStats {
    PoolStats {
        children_hits: CHILDREN_POOL_HITS.try_with(Cell::get).unwrap_or(0),
        children_misses: CHILDREN_POOL_MISSES.try_with(Cell::get).unwrap_or(0),
        large_children_hits: LARGE_CHILDREN_POOL_HITS.try_with(Cell::get).unwrap_or(0),
        large_children_misses: LARGE_CHILDREN_POOL_MISSES.try_with(Cell::get).unwrap_or(0),
        text_spec_hits: TEXT_SPEC_POOL_HITS.try_with(Cell::get).unwrap_or(0),
        text_spec_misses: TEXT_SPEC_POOL_MISSES.try_with(Cell::get).unwrap_or(0),
        handlers_hits: HANDLERS_POOL_HITS.try_with(Cell::get).unwrap_or(0),
        handlers_misses: HANDLERS_POOL_MISSES.try_with(Cell::get).unwrap_or(0),
        exact_str_hits: EXACT_STR_POOL_HITS.try_with(Cell::get).unwrap_or(0),
        exact_str_misses: EXACT_STR_POOL_MISSES.try_with(Cell::get).unwrap_or(0),
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[cold]
#[inline(never)]
pub(super) fn reset_pool_stats() {
    CHILDREN_POOL_HITS.try_with(|c| c.set(0)).ok();
    CHILDREN_POOL_MISSES.try_with(|c| c.set(0)).ok();
    LARGE_CHILDREN_POOL_HITS.try_with(|c| c.set(0)).ok();
    LARGE_CHILDREN_POOL_MISSES.try_with(|c| c.set(0)).ok();
    TEXT_SPEC_POOL_HITS.try_with(|c| c.set(0)).ok();
    TEXT_SPEC_POOL_MISSES.try_with(|c| c.set(0)).ok();
    HANDLERS_POOL_HITS.try_with(|c| c.set(0)).ok();
    HANDLERS_POOL_MISSES.try_with(|c| c.set(0)).ok();
    EXACT_STR_POOL_HITS.try_with(|c| c.set(0)).ok();
    EXACT_STR_POOL_MISSES.try_with(|c| c.set(0)).ok();
}

#[cfg(any(test, feature = "test-helpers"))]
#[cold]
#[inline(never)]
pub(super) fn children_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| {
            cell.try_borrow()
                .map_or(0, |p| p.children.iter().map(Vec::len).sum())
        })
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[cold]
#[inline(never)]
pub(super) fn large_children_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| {
            cell.try_borrow().map_or(0, |p| {
                p.large_children.iter().filter(|s| s.is_some()).count()
            })
        })
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[cold]
#[inline(never)]
pub(super) fn exact_str_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| {
            cell.try_borrow()
                .map_or(0, |p| p.exact_str_bufs.iter().map(Vec::len).sum())
        })
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[cold]
#[inline(never)]
pub(super) fn text_spec_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| cell.try_borrow().map_or(0, |p| p.text_specs.len()))
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[cold]
#[inline(never)]
pub(super) fn handlers_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| cell.try_borrow().map_or(0, |p| p.handlers.len()))
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[cold]
#[inline(never)]
pub(super) fn pool_bytes() -> usize {
    EL_POOL
        .try_with(|cell| cell.try_borrow().map_or(0, |p| p.retained_bytes()))
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[cold]
#[inline(never)]
pub(super) fn recomputed_pool_bytes() -> usize {
    EL_POOL
        .try_with(|cell| cell.try_borrow().map_or(0, |p| p.recomputed_retained_bytes()))
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[cold]
#[inline(never)]
pub(super) fn pool_gauge_bytes() -> usize {
    EL_POOL
        .try_with(|cell| cell.try_borrow().map_or(0, |p| p.lease.bytes()))
        .unwrap_or(0)
}
