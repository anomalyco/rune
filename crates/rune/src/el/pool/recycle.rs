//! Batched iterative `El` child recycling backed by reusable thread-local scratch buffers so
//! steady-state multi-child `El::drop` performs zero heap allocations while falling back cleanly
//! on re-entrant drops.

use std::cell::RefCell;
use std::rc::Rc;

use crate::el::{El, TextSpec};

use super::{EL_POOL, children_cap_poolable, ensure_rest_hooks_registered, harvest_text_spec};

struct RecycleScratch {
    work: Vec<Vec<El>>,
    bufs: Vec<Vec<El>>,
    specs: Vec<Rc<TextSpec>>,
    strs: Vec<(usize, Vec<u8>)>,
}

impl RecycleScratch {
    const fn new() -> Self {
        Self {
            work: Vec::new(),
            bufs: Vec::new(),
            specs: Vec::new(),
            strs: Vec::new(),
        }
    }

    #[inline]
    fn clear(&mut self) {
        self.work.clear();
        self.bufs.clear();
        self.specs.clear();
        self.strs.clear();
    }

    fn clear_and_shrink(&mut self) {
        self.clear();
        self.work.shrink_to(0);
        self.bufs.shrink_to(0);
        self.specs.shrink_to(0);
        self.strs.shrink_to(0);
    }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        self.work
            .capacity()
            .saturating_mul(std::mem::size_of::<Vec<El>>())
            .saturating_add(
                self.bufs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Vec<El>>()),
            )
            .saturating_add(
                self.specs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Rc<TextSpec>>()),
            )
            .saturating_add(
                self.strs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(usize, Vec<u8>)>()),
            )
    }
}

/// Clears all scratch vectors on drop (including unwind inside a child's `Drop` impl) so TLS
/// scratch never retains stale elements across calls.
struct ScratchClear<'a>(&'a mut RecycleScratch);

impl Drop for ScratchClear<'_> {
    #[inline]
    fn drop(&mut self) {
        self.0.clear();
    }
}

thread_local! {
    static RECYCLE_SCRATCH: RefCell<RecycleScratch> = const { RefCell::new(RecycleScratch::new()) };
}

fn recycle_with_scratch(root: Vec<El>, scratch: &mut RecycleScratch) {
    let mut guard = ScratchClear(scratch);
    guard.0.work.push(root);
    while let Some(mut cur) = guard.0.work.pop() {
        for mut el in cur.drain(..) {
            if let Some(t) = el.text.take() {
                let (rc, sb) = harvest_text_spec(t.into_rc());
                if let Some(r) = rc {
                    guard.0.specs.push(r);
                }
                if let Some(str_buf) = sb {
                    guard.0.strs.push(str_buf);
                }
            }
            if el.children.capacity() != 0 {
                let nested = std::mem::take(&mut el.children);
                if !nested.is_empty() {
                    guard.0.work.push(nested);
                } else if children_cap_poolable(nested.capacity()) {
                    guard.0.bufs.push(nested);
                }
            }
            drop(el);
        }
        if children_cap_poolable(cur.capacity()) {
            guard.0.bufs.push(cur);
        }
    }
    if guard.0.bufs.is_empty() && guard.0.specs.is_empty() && guard.0.strs.is_empty() {
        return;
    }
    ensure_rest_hooks_registered();
    let (mut rej_bufs, mut rej_specs, mut rej_strs) = (Vec::new(), Vec::new(), Vec::new());
    EL_POOL
        .try_with(|cell| {
            let Ok(mut pool) = cell.try_borrow_mut() else {
                return;
            };
            for v in guard.0.bufs.drain(..) {
                if let Some(r) = pool.park_any_children_no_sync(v) {
                    rej_bufs.push(r);
                }
            }
            for r in guard.0.specs.drain(..) {
                if let Some(rej) = pool.park_text_spec_no_sync(r) {
                    rej_specs.push(rej);
                }
            }
            for (len, b) in guard.0.strs.drain(..) {
                if let Some(rej) = pool.park_exact_str_buf_no_sync(len, b) {
                    rej_strs.push(rej);
                }
            }
            pool.sync_gauge();
        })
        .ok();
    drop((rej_bufs, rej_specs, rej_strs));
}

#[inline(never)]
pub(super) fn recycle_children_batched(root: Vec<El>) {
    let mut pending = Some(root);
    RECYCLE_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut()
                && let Some(r) = pending.take()
            {
                ensure_rest_hooks_registered();
                recycle_with_scratch(r, &mut scratch);
            }
        })
        .ok();
    if let Some(r) = pending {
        let mut local = RecycleScratch::new();
        recycle_with_scratch(r, &mut local);
    }
}

/// Clears and shrinks the thread-local batched-recycle scratch buffers to `0` capacity.
pub(super) fn clear_scratch() {
    RECYCLE_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                scratch.clear_and_shrink();
            }
        })
        .ok();
}

#[cfg(test)]
pub(crate) fn scratch_heap_bytes() -> usize {
    RECYCLE_SCRATCH
        .try_with(|cell| cell.try_borrow().map_or(0, |s| s.heap_bytes()))
        .unwrap_or(0)
}
