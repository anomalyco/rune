//! Late dependencies belong to live rows, not to every row ever visited.
//!
//! A region and its ancestors share the row source's record. Removing a row removes its
//! layout, tracked and nested-list dependencies together, without sorting a list-wide union.

use std::cell::RefCell;
use std::rc::Rc;

use super::reads::{Reads, Replayed, Seen};
use super::SCOPES;

#[derive(Clone, Default)]
pub(crate) struct Deferred(Rc<RefCell<crate::runtime::HashMap<usize, Reads>>>);

impl Deferred {
    pub(crate) fn capture() -> Option<Self> {
        SCOPES.with_borrow_mut(|scopes| {
            let s = scopes.last_mut().filter(|s| !s.verifying)?;
            let frame = s.reads.last_mut()?;
            let deferred = Self::default();
            frame.deferred.push(deferred.clone());
            Some(deferred)
        })
    }

    pub(super) fn same(&self, other: &Self) -> bool { Rc::ptr_eq(&self.0, &other.0) }

    pub(super) fn check_deps_inline_with(
        &self,
        now: &mut Option<(u64, u64)>,
    ) -> crate::tracked::DepsCheck {
        for r in self.0.borrow().values() {
            match r.check_deps_inline_with(now) {
                crate::tracked::DepsCheck::Hold => {}
                other => return other,
            }
        }
        crate::tracked::DepsCheck::Hold
    }

    pub(super) fn collect_deps(&self, out: &mut super::reads::DepScratch) {
        for r in self.0.borrow().values() {
            r.collect_deps(out);
        }
    }

    pub(super) fn has_tracked(&self) -> bool {
        self.0.borrow().values().any(Reads::has_tracked)
    }

    pub(super) fn holds_sync(&self, seen: Option<&Seen>) -> bool {
        self.0.borrow().values().all(|r| r.holds_sync(seen))
    }

    pub(super) fn replay_cx(&self, replayed: &mut Replayed) {
        for read in self.0.borrow().values() { read.replay_cx(replayed); }
    }

    pub(crate) fn insert(&self, index: usize, reads: Reads) {
        self.0.borrow_mut().insert(index, reads);
    }

    pub(crate) fn retain(&self, mut live: impl FnMut(usize) -> bool) {
        let mut rows = self.0.borrow_mut();
        rows.retain(|&index, _| live(index));
        let capacity = (rows.len() * 4).max(64);
        if rows.capacity() > capacity { rows.shrink_to(capacity); }
    }

    pub(crate) fn reads(&self) -> Reads {
        Reads { deferred: vec![self.clone()], ..Reads::default() }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize { self.0.borrow().len() }
}
