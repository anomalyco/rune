//! Scoped pending-math tracking for eager and lazily built (windowed) Markdown rows.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::cache::Rows;
use super::{GENERATION, MathSrcKey, PendingMath};

/// Maximum distinct pending `(src, display)` entries retained per row via deferred merges.
pub(super) const MAX_WAITING_PER_ROW: usize = 256;
/// Maximum total source bytes retained per row via deferred merges (64 KiB).
pub(super) const MAX_WAITING_BYTES_PER_ROW: usize = 64 * 1024;

rune_core::tls::thread_local! {
    // Scoped synchronous build stack popped on `Drop` by `CollectGuard`; never persists past `collect`.
    pub(super) static COLLECTING: RefCell<Vec<PendingMath>> = const { RefCell::new(Vec::new()) };
    // Active enclosing row keys so lazy virtual row builders capture every enclosing owner key.
    static COLLECT_KEYS: RefCell<Vec<Rc<str>>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn rows_slot() -> Rc<RefCell<Rows>> {
    rune::runtime_slot(Rows::default, None)
}

#[inline]
pub(super) fn waiting_bytes(waiting: &[(MathSrcKey, u64)]) -> usize {
    waiting.iter().map(|(k, _)| k.src.len()).sum()
}

/// Inserts sorted, deduplicated `incoming` entries into sorted, deduplicated `dst` without
/// re-sorting `dst`, retaining the earliest seen finish count per key and switching to
/// conservative `overflow_gen` invalidation if the per-row entry or source-byte cap is exceeded.
#[allow(clippy::too_many_arguments)]
pub(super) fn merge_waiting(
    dst: &mut PendingMath,
    dst_bytes: &mut usize,
    waiting_gen: &mut Option<u64>,
    overflow_gen: &mut Option<u64>,
    incoming: PendingMath,
    start_gen: u64,
) {
    if let Some(since) = overflow_gen {
        *since = (*since).min(start_gen);
        return;
    }
    if incoming.is_empty() {
        return;
    }
    let earliest = waiting_gen.map_or(start_gen, |g| g.min(start_gen));
    *waiting_gen = Some(earliest);
    if dst.is_empty() {
        let total = incoming.iter().fold(0usize, |acc, (k, _)| acc.saturating_add(k.src.len()));
        if incoming.len() <= MAX_WAITING_PER_ROW && total <= MAX_WAITING_BYTES_PER_ROW {
            *dst = incoming;
            *dst_bytes = total;
            return;
        }
    }
    let mut lo = 0usize;
    for (src_key, seen) in incoming {
        match dst[lo..].binary_search_by(|(k, _)| k.cmp(&src_key)) {
            Ok(rel) => {
                let idx = lo + rel;
                if seen < dst[idx].1 {
                    dst[idx].1 = seen;
                }
                lo = idx + 1;
            }
            Err(rel) => {
                let idx = lo + rel;
                let next_bytes = dst_bytes.saturating_add(src_key.src.len());
                if dst.len() >= MAX_WAITING_PER_ROW || next_bytes > MAX_WAITING_BYTES_PER_ROW {
                    *overflow_gen = Some(earliest);
                    return;
                }
                dst.insert(idx, (src_key, seen));
                *dst_bytes = next_bytes;
                lo = idx + 1;
            }
        }
    }
}

struct CollectGuard {
    active: bool,
    pushed_keys: usize,
}

impl CollectGuard {
    fn push(key: Rc<str>) -> Self {
        COLLECTING.with_borrow_mut(|stack| stack.push(Vec::new()));
        COLLECT_KEYS.with_borrow_mut(|stack| stack.push(key));
        Self { active: true, pushed_keys: 1 }
    }

    fn push_many(keys: &[Rc<str>]) -> Self {
        COLLECTING.with_borrow_mut(|stack| stack.push(Vec::new()));
        COLLECT_KEYS.with_borrow_mut(|stack| stack.extend(keys.iter().cloned()));
        Self { active: true, pushed_keys: keys.len() }
    }

    fn finish(mut self) -> PendingMath {
        self.active = false;
        let n = self.pushed_keys;
        COLLECT_KEYS.with_borrow_mut(|stack| { let keep = stack.len().saturating_sub(n); stack.truncate(keep); });
        COLLECTING.with_borrow_mut(|stack| stack.pop()).unwrap_or_default()
    }
}

impl Drop for CollectGuard {
    fn drop(&mut self) {
        if self.active {
            let n = self.pushed_keys;
            COLLECT_KEYS
                .try_with(|cell| {
                    if let Ok(mut stack) = cell.try_borrow_mut() {
                        let keep = stack.len().saturating_sub(n);
                        stack.truncate(keep);
                    }
                })
                .ok();
            COLLECTING
                .try_with(|cell| {
                    if let Ok(mut stack) = cell.try_borrow_mut() {
                        stack.pop();
                    }
                })
                .ok();
        }
    }
}

#[inline]
fn finish_scope(guard: CollectGuard) -> PendingMath {
    let mut waiting = guard.finish();
    rune_core::sort::small_sort_unstable_by(&mut waiting, |a, b| a < b);
    waiting.dedup_by(|a, b| a.0 == b.0);
    if !waiting.is_empty() {
        COLLECTING.with_borrow_mut(|stack| {
            if let Some(outer) = stack.last_mut() {
                outer.extend_from_slice(&waiting);
            }
        });
    }
    waiting
}

pub(super) fn collect<R>(key: &str, f: impl FnOnce() -> R) -> R {
    let runtime_id = rune::current_runtime_id();
    let start_gen = GENERATION.load(Ordering::Acquire);
    let guard = CollectGuard::push(Rc::from(key));
    let out = f();
    let waiting = finish_scope(guard);
    rows_slot().borrow_mut().set_waiting_at(runtime_id, key, waiting, start_gen);
    out
}

/// Returns all active enclosing [`collect`] row keys from outermost to innermost, if any.
pub(crate) fn current_keys() -> Option<Rc<[Rc<str>]>> {
    COLLECT_KEYS.with_borrow(|stack| {
        if stack.is_empty() {
            return None;
        }
        let mut out = Vec::with_capacity(stack.len());
        for key in stack.iter() {
            if let Some(pos) = out.iter().position(|prev| prev == key) {
                out.remove(pos);
            }
            out.push(Rc::clone(key));
        }
        Some(Rc::from(out))
    })
}

/// Runs a lazily built child (such as a windowed Markdown block or table row) under all captured
/// enclosing `keys` and merges newly discovered pending math into each owner row without wiping
/// sibling entries.
pub(crate) fn with_deferred<R>(keys: &[Rc<str>], f: impl FnOnce() -> R) -> R {
    let Some((last, rest)) = keys.split_last() else {
        return f();
    };
    let runtime_id = rune::current_runtime_id();
    // Sample generation before `f` so a worker finishing mid-build still invalidates an overflowed row.
    let start_gen = GENERATION.load(Ordering::Acquire);
    let guard = CollectGuard::push_many(keys);
    let out = f();
    let waiting = finish_scope(guard);
    if !waiting.is_empty() {
        let slot = rows_slot();
        let mut rows = slot.borrow_mut();
        for (idx, key) in rest.iter().enumerate() {
            if !keys[idx + 1..].contains(key) {
                rows.extend_waiting(runtime_id, key, waiting.clone(), start_gen);
            }
        }
        rows.extend_waiting(runtime_id, last, waiting, start_gen);
    }
    out
}

pub(super) fn note_pending(pending_src: Option<Arc<str>>, trimmed: &str, display: bool, seen: u64) {
    COLLECTING.with_borrow_mut(|stack| {
        if let Some(top) = stack.last_mut() {
            let src = pending_src.unwrap_or_else(|| Arc::from(trimmed));
            top.push((MathSrcKey { src, display }, seen));
        }
    });
}
