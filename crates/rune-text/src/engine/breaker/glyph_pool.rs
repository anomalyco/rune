//! Byte-bounded thread-local recycle pool for boxed [`InlineGlyphStorage`] allocations.
//!
//! `BrokenParagraph` stores inline glyph geometry and mask slots in a lazily allocated
//! `Box<InlineGlyphStorage>` to stay within `<= 200 B` (64-bit) / `<= 128 B` (32-bit).
//! Re-breaking resets that slot to `None` and the next paint repopulates it; this pool parks
//! cleared, non-redacted boxes (and their four hot `Vec` capacities) so resize/paint loops
//! avoid churning five heap allocations per painted paragraph.
//!
//! Retained bytes are leased on `rune.text.caches` (`CACHES_GAUGE`) via [`CacheLease`] and
//! drained to `0 B` on idle rest, cold trim, hidden-window release, thread rest hooks, and
//! thread exit (via `try_with`, with all deallocations performed outside TLS borrows).

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::VecDeque;

use super::InlineGlyphStorage;
use crate::layout::cache::CacheLease;

/// Maximum boxed `InlineGlyphStorage` entries retained per thread.
pub(super) const MAX_SLOTS: usize = 64;

/// Maximum retained heap bytes per thread (matching `RECYCLE_POOL_MAX_BYTES` in `layout::cache`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(super) const MAX_BYTES: usize = 512 << 10;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(super) const MAX_BYTES: usize = 128 << 10;

/// Minimum glyph-count baseline used when rejecting oversized buffers (`cap <= 4 * max(n, 256)`).
const MIN_FIT_GLYPHS: usize = 256;

#[derive(Default)]
struct InlineGlyphPool {
    slots: VecDeque<(Box<InlineGlyphStorage>, usize)>,
    bytes: usize,
    lease: CacheLease,
    rest_hook_registered: bool,
}

impl InlineGlyphPool {
    #[inline]
    fn sync_lease(&mut self) {
        self.lease.set(self.bytes);
    }

    fn select_slot_index(&self, glyphs: usize) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let max_cap = glyphs.max(MIN_FIT_GLYPHS).saturating_mul(4);
        let mut best_ge: Option<(usize, usize)> = None;
        let mut best_lt: Option<(usize, usize)> = None;
        for (i, (storage, _)) in self.slots.iter().enumerate() {
            let cap = storage.broken_glyphs.capacity();
            if cap > max_cap {
                continue;
            }
            if cap >= glyphs {
                if best_ge.is_none_or(|(_, bc)| cap < bc) {
                    best_ge = Some((i, cap));
                }
            } else if best_lt.is_none_or(|(_, bc)| cap >= bc) {
                best_lt = Some((i, cap));
            }
        }
        best_ge.or(best_lt).map(|(i, _)| i)
    }
}

rune_core::tls::thread_local! {
    static INLINE_GLYPH_POOL: RefCell<InlineGlyphPool> = RefCell::new(InlineGlyphPool::default());
}

#[cold]
#[inline(never)]
fn register_rest_hook() {
    rune_core::rest_hooks::register_thread_rest_hook(clear);
}

/// Clears `storage` (dropping any sparse `large_broken_glyph_ids` capacity and resetting
/// `mask_stamp`) and parks it in this thread's bounded pool when `1..=MAX_BYTES`.
pub(crate) fn park(mut storage: Box<InlineGlyphStorage>) {
    // Clear and release sparse overflow capacity outside any TLS borrow.
    storage.clear();
    if storage.large_broken_glyph_ids.capacity() > 0 {
        storage.large_broken_glyph_ids = Vec::new();
    }
    let bytes = storage.heap_bytes();
    if bytes == 0 || bytes > MAX_BYTES {
        return;
    }
    let mut pending = Some(storage);
    let mut evicted_first: Option<Box<InlineGlyphStorage>> = None;
    let mut evicted_rest: Vec<Box<InlineGlyphStorage>> = Vec::new();
    let mut need_hook = false;
    INLINE_GLYPH_POOL
        .try_with(|cell| {
            let Ok(mut pool) = cell.try_borrow_mut() else {
                return;
            };
            while !pool.slots.is_empty()
                && (pool.slots.len() >= MAX_SLOTS || pool.bytes.saturating_add(bytes) > MAX_BYTES)
            {
                if let Some((old, old_bytes)) = pool.slots.pop_front() {
                    pool.bytes = pool.bytes.saturating_sub(old_bytes);
                    if evicted_first.is_none() {
                        evicted_first = Some(old);
                    } else {
                        evicted_rest.push(old);
                    }
                }
            }
            if let Some(entry) = pending.take() {
                pool.slots.push_back((entry, bytes));
                pool.bytes = pool.bytes.saturating_add(bytes);
                pool.sync_lease();
                if !pool.rest_hook_registered {
                    pool.rest_hook_registered = true;
                    need_hook = true;
                }
            }
        })
        .ok();
    drop(evicted_first);
    drop(evicted_rest);
    drop(pending);
    if need_hook {
        register_rest_hook();
    }
}

/// Parks `storage` unless `redacted` is set, dropping redacted buffers immediately.
#[inline]
pub(super) fn park_opt(storage: Option<Box<InlineGlyphStorage>>, redacted: bool) {
    if !redacted && let Some(g) = storage {
        park(g);
    }
}

/// Removes and returns the best-fitting pooled storage for `glyphs`, or `Box::default()`.
pub(super) fn take(glyphs: usize) -> Box<InlineGlyphStorage> {
    INLINE_GLYPH_POOL
        .try_with(|cell| {
            let Ok(mut pool) = cell.try_borrow_mut() else {
                return None;
            };
            let idx = pool.select_slot_index(glyphs)?;
            let (storage, bytes) = pool.slots.remove(idx)?;
            pool.bytes = pool.bytes.saturating_sub(bytes);
            pool.sync_lease();
            Some(storage)
        })
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Takes a pooled buffer sized for `glyphs`, or allocates a fresh one when `redacted` is set.
#[inline]
pub(super) fn take_for(glyphs: usize, redacted: bool) -> Box<InlineGlyphStorage> {
    if redacted { Box::default() } else { take(glyphs) }
}

/// Drains this thread's pool and backing queue buffer to `0 B`, dropping boxes outside the borrow.
pub(crate) fn clear() {
    let drained = INLINE_GLYPH_POOL
        .try_with(|cell| {
            let Ok(mut pool) = cell.try_borrow_mut() else {
                return VecDeque::new();
            };
            let old = std::mem::take(&mut pool.slots);
            pool.bytes = 0;
            pool.sync_lease();
            old
        })
        .unwrap_or_default();
    drop(drained);
}

#[cfg(test)]
pub(super) fn stats() -> (usize, usize, usize) {
    INLINE_GLYPH_POOL
        .try_with(|cell| {
            let pool = cell.borrow();
            (pool.slots.len(), pool.bytes, pool.lease.bytes())
        })
        .unwrap_or((0, 0, 0))
}
