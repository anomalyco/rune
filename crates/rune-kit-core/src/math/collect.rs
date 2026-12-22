//! Scoped pending-math tracking for eager and lazily built (windowed) Markdown rows.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use super::cache::Rows;
use super::{MathSrcKey, PendingMath};

rune_core::tls::thread_local! {
    // Scoped synchronous build stack popped on `Drop` by `CollectGuard`; never persists past `collect`.
    pub(super) static COLLECTING: RefCell<Vec<PendingMath>> = const { RefCell::new(Vec::new()) };
    // Active row keys in lockstep with `COLLECTING` so lazy virtual row builders capture the owner key.
    static COLLECT_KEYS: RefCell<Vec<Rc<str>>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn rows_slot() -> Rc<RefCell<Rows>> {
    rune::runtime_slot(Rows::default, None)
}

struct CollectGuard {
    active: bool,
}

impl CollectGuard {
    fn push(key: Rc<str>) -> Self {
        COLLECTING.with_borrow_mut(|stack| stack.push(Vec::new()));
        COLLECT_KEYS.with_borrow_mut(|stack| stack.push(key));
        Self { active: true }
    }

    fn finish(mut self) -> PendingMath {
        self.active = false;
        COLLECT_KEYS.with_borrow_mut(|stack| {
            stack.pop();
        });
        COLLECTING.with_borrow_mut(|stack| stack.pop()).unwrap_or_default()
    }
}

impl Drop for CollectGuard {
    fn drop(&mut self) {
        if self.active {
            COLLECT_KEYS
                .try_with(|cell| {
                    if let Ok(mut stack) = cell.try_borrow_mut() {
                        stack.pop();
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
    let guard = CollectGuard::push(Rc::from(key));
    let out = f();
    let waiting = finish_scope(guard);
    rows_slot().borrow_mut().set_waiting(runtime_id, key, waiting);
    out
}

/// Returns the innermost active [`collect`] row key, if a collection scope is currently open.
pub(crate) fn current_key() -> Option<Rc<str>> {
    COLLECT_KEYS.with_borrow(|stack| stack.last().cloned())
}

/// Runs a lazily built child (such as a windowed Markdown block or table row) under `key` and
/// merges any newly discovered pending math into `Rows[key]` without discarding sibling entries.
pub(crate) fn with_deferred<R>(key: &Rc<str>, f: impl FnOnce() -> R) -> R {
    let runtime_id = rune::current_runtime_id();
    let guard = CollectGuard::push(Rc::clone(key));
    let out = f();
    let waiting = finish_scope(guard);
    if !waiting.is_empty() {
        rows_slot().borrow_mut().extend_waiting(runtime_id, key, waiting);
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
