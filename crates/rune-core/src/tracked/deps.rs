//! Pull-validated dependency edges recorded inside a [`super::Reads`] scope.

use std::rc::Weak;

/// Maximum recursive inline validation depth before falling back to full pull-validation.
const MAX_INLINE_DEPTH: u8 = 64;

/// Result of a pure, no-user-code inline revision check on a [`PullDep`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InlineRev {
    /// Cleanly validated without invoking user closures, at this output revision.
    Rev(u64),
    /// Uninitialized, cleared, or ad-hoc dirty/changed (cannot recompute on pull).
    Empty,
    /// Requires pull-validation outside caller borrows (dirty computed selector, changed upstream
    /// key, active cycle check, or inline recursion depth reached).
    NeedsPull,
}

/// Result of checking a single [`RecordedDep`] inline without running user closures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InlineHold {
    Holds,
    Missed,
    NeedsPull,
}

/// Result of checking a slice of [`RecordedDep`] inline in first-read order.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DepsCheck {
    /// Every selector dependency still holds at its recorded revision (no pull needed).
    Hold,
    /// The first changed, cleared, or dropped dependency `(selector_id, recorded_rev)`.
    Missed(u64, u64),
    /// A dependency must be pull-validated outside caller borrows.
    NeedsPull,
}

/// Pull-validated dependency node recorded in a [`super::Reads`] scope (implemented by
/// [`Selector`](crate::Selector)).
pub(crate) trait PullDep {
    /// Pull-validates the dependency (updating dynamic edges even on equality cutoff) and returns
    /// its current validated output revision, or `None` if cleared, uninitialized, or ad-hoc dirty.
    fn validated_rev(&self) -> Option<u64>;

    /// Whether this dependency is already verified clean at `epoch`.
    fn is_verified_at(&self, epoch: (u64, u64)) -> bool;

    /// Checks whether this dependency is still clean without invoking any user closure, equality
    /// comparator, or value `Drop`. Clean nodes stamp `verified_epoch = now` so shared diamond
    /// branches stay O(V + E).
    fn try_validated_rev_inline(&self, now: (u64, u64), depth: u8) -> InlineRev;
}

/// Weak dependency edge to a pull-validated [`Selector`](crate::Selector) at a recorded `rev`.
///
/// Never keeps the upstream selector alive; once dropped, [`holds`](Self::holds) returns `false`.
#[doc(hidden)]
#[derive(Clone)]
pub struct RecordedDep {
    id: u64,
    rev: u64,
    dep: Weak<dyn PullDep>,
}

impl std::fmt::Debug for RecordedDep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordedDep")
            .field("id", &self.id)
            .field("rev", &self.rev)
            .field("alive", &(self.dep.strong_count() > 0))
            .finish()
    }
}

impl RecordedDep {
    #[inline]
    pub(crate) fn new(id: u64, rev: u64, dep: Weak<dyn PullDep>) -> Self {
        Self { id, rev, dep }
    }

    /// Unique monotonic id of the upstream selector.
    #[inline]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Output revision recorded when the upstream selector was read.
    #[inline]
    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// Pull-validates the upstream selector and checks whether its validated output revision still
    /// matches the recorded one.
    #[inline]
    pub fn holds(&self) -> bool {
        self.dep.upgrade().and_then(|d| d.validated_rev()) == Some(self.rev)
    }

    #[inline]
    pub(crate) fn is_verified_at(&self, epoch: (u64, u64)) -> bool {
        self.dep.upgrade().is_some_and(|d| d.is_verified_at(epoch))
    }

    #[inline]
    pub(crate) fn try_holds_inline(&self, now: (u64, u64), depth: u8) -> InlineHold {
        let Some(dep) = self.dep.upgrade() else {
            return InlineHold::Missed;
        };
        match dep.try_validated_rev_inline(now, depth) {
            InlineRev::Rev(rev) if rev == self.rev => InlineHold::Holds,
            InlineRev::Rev(_) | InlineRev::Empty => InlineHold::Missed,
            InlineRev::NeedsPull => InlineHold::NeedsPull,
        }
    }
}

/// Deduplicates recorded selector dependencies while **preserving exact first-read order**,
/// keeping the latest observed revision for repeated reads of the same selector.
///
/// Preserving first-read order is required for short-circuit conditional reads such as
/// `if *valid.read() { *item.read() }`: sorting by id could validate `item` before `valid`.
#[doc(hidden)]
pub fn dedup_deps(deps: &mut Vec<RecordedDep>) {
    if deps.len() < 2 {
        return;
    }
    if deps.len() <= 16 {
        let mut write = 0usize;
        for read in 0..deps.len() {
            let id = deps[read].id;
            if let Some(prev) = deps[..write].iter().position(|d| d.id == id) {
                if deps[read].rev > deps[prev].rev {
                    deps.swap(prev, read);
                }
            } else {
                if write != read {
                    deps.swap(write, read);
                }
                write += 1;
            }
        }
        deps.truncate(write);
        return;
    }
    let mut seen: crate::HashMap<u64, usize> =
        crate::HashMap::with_capacity_and_hasher(deps.len(), Default::default());
    let mut write = 0usize;
    for read in 0..deps.len() {
        // Single probe per dependency: `entry` replaces the `get` + `insert` pair on first reads.
        match seen.entry(deps[read].id) {
            std::collections::hash_map::Entry::Occupied(e) => {
                let prev = *e.get();
                if deps[read].rev > deps[prev].rev {
                    deps.swap(prev, read);
                }
            }
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(write);
                if write != read {
                    deps.swap(write, read);
                }
                write += 1;
            }
        }
    }
    deps.truncate(write);
}

/// Whether every recorded pull-validated selector dependency still holds at its recorded revision,
/// evaluated strictly in first-read order and short-circuiting at the first mismatch.
#[doc(hidden)]
pub fn all_deps_hold(deps: &[RecordedDep]) -> bool {
    deps.iter().all(RecordedDep::holds)
}

/// Checks `deps` strictly in first-read order without invoking user closures, short-circuiting at
/// the first mismatch or dependency that requires pull-validation outside caller borrows.
#[doc(hidden)]
#[inline]
pub fn check_deps_inline(deps: &[RecordedDep], now: (u64, u64)) -> DepsCheck {
    for dep in deps {
        match dep.try_holds_inline(now, MAX_INLINE_DEPTH) {
            InlineHold::Holds => {}
            InlineHold::Missed => return DepsCheck::Missed(dep.id, dep.rev),
            InlineHold::NeedsPull => return DepsCheck::NeedsPull,
        }
    }
    DepsCheck::Hold
}
