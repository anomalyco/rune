//! Late dependencies belong to live rows, not to every row ever visited.
//!
//! A region and its ancestors share the row source's record. Removing a row removes its
//! layout, tracked and nested-list dependencies together, without sorting a list-wide union.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::reads::{Reads, Replayed, Seen};
use super::SCOPES;

#[derive(Default)]
struct DeferredInner {
    rows: RefCell<rune_core::HashMap<usize, Reads>>,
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
        let (out, reads) = super::reads::recording_into(tracked, seed, build);
        if !reads.is_empty() {
            self.0.rows.borrow_mut().insert(index, reads);
        } else {
            super::reads::recycle_reads(reads);
        }
        self.bump();
        out
    }

    #[doc(hidden)] pub fn retain(&self, mut live: impl FnMut(usize) -> bool) {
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
        if rows.len() != before {
            self.bump();
        }
        let capacity = (rows.len() * 4).max(64);
        if rows.capacity() > capacity { rows.shrink_to(capacity); }
    }

    #[doc(hidden)] pub fn shrink_to_fit(&self) {
        let mut rows = self.0.rows.borrow_mut();
        for reads in rows.values_mut() {
            reads.shrink_to_fit();
        }
        let capacity = rows.len().saturating_add(rows.len() / 4).max(8);
        if rows.capacity() > rune_core::hash_usable_cap(capacity) {
            rows.shrink_to(capacity);
        }
    }

    #[doc(hidden)] pub fn reads(&self) -> Reads {
        Reads { deferred: vec![self.clone()], ..Reads::default() }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn len(&self) -> usize { self.0.rows.borrow().len() }
}
