//! Late dependencies belong to live rows, not to every row ever visited.
//!
//! A region and its ancestors share the row source's record. Removing a row removes its
//! layout, tracked and nested-list dependencies together, without sorting a list-wide union.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::reads::{Reads, Replayed, Seen};
use super::SCOPES;

rune_core::tls::thread_local! {
    /// `SCOPES.last().reads.len()` while [`Deferred::record`] captures raw `Tracked` / `Selector`
    /// reads for a `virtual_rows` list built inside a plain `memo` or `cached` (`tracked == false`).
    /// `usize::MAX` when inactive.
    static RAW_ROW_FRAME: Cell<usize> = const { Cell::new(usize::MAX) };
}

struct RawRowGuard(usize);

impl RawRowGuard {
    #[inline]
    fn enter(frame_len: usize) -> Self {
        Self(RAW_ROW_FRAME.with(|c| c.replace(frame_len)))
    }
}

impl Drop for RawRowGuard {
    #[inline]
    fn drop(&mut self) {
        RAW_ROW_FRAME.with(|c| c.set(self.0));
    }
}

#[inline]
fn is_raw_row_scope(frame_len: usize) -> bool {
    RAW_ROW_FRAME.with(Cell::get) == frame_len && crate::tracked::recording_depth() == 1
}

/// Whether `note_reads` should forward nested-region `Selector` deps into the active
/// `tracked::ReadScope` rather than directly onto `frames.last_mut().deps`.
#[inline]
pub(super) fn forwards_deps_to_tracked(frame_len: usize) -> bool {
    crate::tracked::is_recording() && !is_raw_row_scope(frame_len)
}

/// Whether a newly constructed `RowSource` should record raw `Tracked` reads into its owning
/// memo/region's `Deferred` entry (`false` inside a plain `memo` or an untracked row's raw-only
/// capture scope).
#[inline]
pub(crate) fn is_tracked_for_row_source() -> bool {
    if !crate::tracked::is_recording() {
        return false;
    }
    let raw_frame = RAW_ROW_FRAME.with(Cell::get);
    if raw_frame == usize::MAX || crate::tracked::recording_depth() != 1 {
        return true;
    }
    let cur = SCOPES.with_borrow(|s| s.last().filter(|s| !s.verifying).map_or(0, |s| s.reads.len()));
    cur != raw_frame
}

#[derive(Default)]
struct DeferredInner {
    rows: RefCell<rune_core::HashMap<usize, Reads>>,
    /// Raw `Tracked` / `Selector` reads captured for `tracked == false` row sources (built inside
    /// a plain `memo`, `memo_with_hash`, or `cached`). Kept out of `rows` so manual-version caches
    /// still ignore raw `Tracked` reads, while [`Deferred::row_reads`] includes it so an enclosing
    /// `region` invalidates kept or parked mounted rows when their `Tracked` inputs change.
    raw: RefCell<Option<Deferred>>,
    generation: Cell<u64>,
}

#[derive(Clone, Default)]
#[doc(hidden)] pub struct Deferred(Rc<DeferredInner>);

impl Deferred {
    /// Monotonic counter bumped whenever [`Self::record`] or [`Self::retain`] mutates the row map
    /// (including during discarded non-committing probes such as `content_height()`).
    #[inline]
    #[doc(hidden)] pub fn generation(&self) -> u64 {
        self.0.generation.get()
    }

    #[inline]
    fn bump(&self) {
        self.0.generation.set(self.0.generation.get().wrapping_add(1));
    }

    fn ensure_raw(&self) -> Deferred {
        let mut slot = self.0.raw.borrow_mut();
        slot.get_or_insert_with(Self::default).clone()
    }

    #[doc(hidden)] pub fn capture() -> Option<Self> {
        SCOPES.with_borrow_mut(|scopes| {
            let s = scopes.last_mut().filter(|s| !s.verifying)?;
            let frame = s.reads.last_mut()?;
            let deferred = Self::default();
            frame.deferred.push(deferred.clone());
            Some(deferred)
        })
    }

    #[doc(hidden)] pub fn same(&self, other: &Self) -> bool { Rc::ptr_eq(&self.0, &other.0) }

    #[doc(hidden)] pub fn check_deps_inline_with(
        &self,
        now: &mut Option<(u64, u64)>,
    ) -> crate::tracked::DepsCheck {
        for r in self.0.rows.borrow().values() {
            match r.check_deps_inline_with(now) {
                crate::tracked::DepsCheck::Hold => {}
                other => return other,
            }
        }
        crate::tracked::DepsCheck::Hold
    }

    #[doc(hidden)] pub fn collect_deps(&self, out: &mut super::reads::DepScratch) {
        for r in self.0.rows.borrow().values() {
            r.collect_deps(out);
        }
    }

    #[doc(hidden)] pub fn has_tracked(&self) -> bool {
        self.0.rows.borrow().values().any(Reads::has_tracked)
    }

    #[doc(hidden)] pub fn holds_sync(&self, seen: Option<&Seen>) -> bool {
        self.0.rows.borrow().values().all(|r| r.holds_sync(seen))
    }

    #[doc(hidden)] pub fn replay_cx(&self, replayed: &mut Replayed) {
        for read in self.0.rows.borrow().values() { read.replay_cx(replayed); }
    }

    /// Records `build` for virtual row `index`, reusing that row's previous `Reads` buffer
    /// (or a pooled buffer) when present so steady-state row rebuilds avoid vec allocations.
    #[doc(hidden)] pub fn record<R>(&self, index: usize, tracked: bool, build: impl FnOnce() -> R) -> R {
        let seed = self.0.rows.borrow_mut().remove(&index);
        if tracked {
            let (out, reads) = super::reads::recording_into(true, seed, build);
            if !reads.is_empty() {
                self.0.rows.borrow_mut().insert(index, reads);
            } else {
                super::reads::recycle_reads(reads);
            }
            self.bump();
            return out;
        }
        let raw_seed = {
            let raw = self.0.raw.borrow();
            raw.as_ref().and_then(|r| r.0.rows.borrow_mut().remove(&index))
        };
        let ((out, raw_reads), reads) = super::reads::recording_into(false, seed, || {
            let frame_len =
                SCOPES.with_borrow(|s| s.last().filter(|s| !s.verifying).map_or(0, |s| s.reads.len()));
            let raw_scope = crate::tracked::ReadScope::new();
            let guard = RawRowGuard::enter(frame_len);
            let out = build();
            drop(guard);
            let mut raw_reads = raw_seed.map_or_else(super::reads::take_pooled_reads, |mut r| {
                r.clear();
                r
            });
            raw_scope.finish_generational_into(&mut raw_reads.states, &mut raw_reads.deps);
            (out, raw_reads)
        });
        if !reads.is_empty() {
            self.0.rows.borrow_mut().insert(index, reads);
        } else {
            super::reads::recycle_reads(reads);
        }
        if !raw_reads.is_empty() {
            let raw = self.ensure_raw();
            raw.0.rows.borrow_mut().insert(index, raw_reads);
            raw.bump();
        } else {
            super::reads::recycle_reads(raw_reads);
        }
        self.bump();
        out
    }

    #[doc(hidden)] pub fn retain(&self, mut live: impl FnMut(usize) -> bool) {
        self.retain_inner(&mut live);
    }

    fn retain_inner(&self, live: &mut dyn FnMut(usize) -> bool) {
        let mut changed = false;
        {
            let mut rows = self.0.rows.borrow_mut();
            let before = rows.len();
            rows.retain(|&index, reads| {
                if live(index) {
                    true
                } else {
                    super::reads::recycle_reads(std::mem::take(reads));
                    false
                }
            });
            changed |= rows.len() != before;
            let capacity = (rows.len() * 4).max(64);
            if rows.capacity() > capacity { rows.shrink_to(capacity); }
        }
        let raw = self.0.raw.borrow().clone();
        if let Some(raw) = raw {
            let before = raw.generation();
            raw.retain_inner(live);
            changed |= raw.generation() != before;
        }
        if changed {
            self.bump();
        }
    }

    #[doc(hidden)] pub fn shrink_to_fit(&self) {
        {
            let mut rows = self.0.rows.borrow_mut();
            for reads in rows.values_mut() {
                reads.shrink_to_fit();
            }
            let capacity = rows.len().saturating_add(rows.len() / 4).max(8);
            if rows.capacity() > rune_core::hash_usable_cap(capacity) {
                rows.shrink_to(capacity);
            }
        }
        let raw = self.0.raw.borrow().clone();
        if let Some(raw) = raw {
            raw.shrink_to_fit();
        }
    }

    #[doc(hidden)] pub fn reads(&self) -> Reads {
        Reads { deferred: vec![self.clone()], ..Reads::default() }
    }

    /// Reads governing whether a `VirtualList`'s mounted rows may stay kept across a commit.
    /// When `!tracked`, also attaches the sidecar `raw` record so `Tracked` and `Selector` reads
    /// performed by mounted or later remounted rows invalidate kept and parked windows without
    /// invalidating the enclosing manual-version `memo` or `cached` entry.
    #[doc(hidden)] pub fn row_reads(&self, tracked: bool) -> Reads {
        if tracked {
            return self.reads();
        }
        Reads { deferred: vec![self.clone(), self.ensure_raw()], ..Reads::default() }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn len(&self) -> usize { self.0.rows.borrow().len() }
}
