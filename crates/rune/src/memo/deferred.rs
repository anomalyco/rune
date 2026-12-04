//! Dependencies discovered after a region returns, while its virtual rows are mounted.
//!
//! Ancestors share this record rather than copying an empty list during view construction.
//! It belongs to the row source, so detached trees and different windows never alias it.

use std::cell::RefCell;
use std::rc::Rc;

use super::reads::{Reads, Replayed, Seen, dedup_states, note_reads};
use super::SCOPES;

#[derive(Clone, Default)]
pub(crate) struct Deferred(Rc<RefCell<Reads>>);

impl Deferred {
    /// Share with the active memo frame; ancestors inherit this same handle on reuse.
    pub(crate) fn capture() -> Option<Self> {
        SCOPES.with_borrow_mut(|scopes| {
            let frame = scopes.last_mut()?.reads.last_mut()?;
            let deferred = Self::default();
            frame.deferred.push(deferred.clone());
            Some(deferred)
        })
    }

    pub(super) fn same(&self, other: &Self) -> bool { Rc::ptr_eq(&self.0, &other.0) }

    pub(super) fn holds(&self, seen: Option<&Seen>) -> bool { self.0.borrow().holds(seen) }

    pub(super) fn replay_cx(&self, replayed: &mut Replayed) { self.0.borrow().replay_cx(replayed); }

    pub(crate) fn replace(&self, reads: &Reads) {
        self.0.borrow_mut().clone_from(reads);
    }

    pub(crate) fn extend(&self, reads: Reads) {
        let mut own = self.0.borrow_mut();
        note_reads(std::slice::from_mut(&mut *own), &reads.cx, &reads.states, &reads.deferred);
        dedup_states(&mut own.states);
    }
}
