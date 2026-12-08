//! A single, owned cache entry computed from tracked state.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::tracked::{Reads, tracked_reads};

/// A value recomputed only when its key or a [`Tracked`](crate::Tracked) input changes.
///
/// Store this on your window's state (or in a slot); each instance owns exactly one entry.
/// Both cold computations and cache hits propagate their tracked reads to an enclosing
/// region or derived computation. It also works in polls and handlers, outside a view.
///
/// Hits check O(number of tracked inputs), clone an `Rc`, and never run the closure.
/// The cache itself allocates nothing on a hit; an enclosing read recorder may grow.
/// Only tracked reads are automatic: include plain inputs in [`get_or_compute`](Self::get_or_compute)'s
/// key. Layout, environment, time and other side effects are not tracked here. Use pure
/// computations, and do not mutate their inputs while computing.
///
/// ```
/// use rune_core::{Derived, Tracked};
///
/// let cache = Derived::new();
/// let mut names = Tracked::new(vec!["Ada", "Grace"]);
/// let first = cache.get(|| names.join(", "));
/// let same = cache.get(|| panic!("unchanged inputs"));
/// assert!(std::rc::Rc::ptr_eq(&first, &same));
/// names.push("Linus");
/// assert_eq!(&*cache.get(|| names.join(", ")), "Ada, Grace, Linus");
/// // A plain input belongs in the key:
/// let separator = " / ";
/// let joined = cache.get_or_compute(separator, || names.join(separator));
/// assert_eq!(&*joined, "Ada / Grace / Linus");
/// ```
pub struct Derived<T> {
    entry: RefCell<Option<Entry<T>>>,
}

struct Entry<T> {
    key: u64,
    reads: Reads,
    value: Rc<T>,
}

impl<T> Derived<T> {
    /// An empty cache. No computation or allocation happens until the first get.
    pub const fn new() -> Self {
        Self { entry: RefCell::new(None) }
    }

    /// Reuse the value while every tracked input still holds.
    pub fn get(&self, compute: impl FnOnce() -> T) -> Rc<T> {
        self.get_or_compute((), compute)
    }

    /// Reuse the value while `key` and every tracked input still hold.
    ///
    /// The key is hashed, as with `rune::region_with`. Include any untracked input the
    /// closure uses. A panicking computation leaves the previous entry intact and restores
    /// the enclosing read recorder; the next call can retry.
    /// Re-entering this cache during computation panics, including mutual recursion.
    pub fn get_or_compute(&self, key: impl Hash, compute: impl FnOnce() -> T) -> Rc<T> {
        self.compute_entry(key, compute, |_, _| false)
    }

    /// Like [`get`](Self::get), but when recomputed to a value equal to the previously cached one,
    /// reuses the existing `Rc<T>` allocation instead of allocating a new one.
    ///
    /// Upstream tracked reads are still forwarded to any enclosing `region` or `Derived` scope so
    /// pull-based outer consumers never pin to a stale output. Callers wanting outer-region cutoff
    /// can compare [`Rc::ptr_eq`] or evaluate outside the region and pass the value to
    /// `region_with`.
    pub fn get_eq(&self, compute: impl FnOnce() -> T) -> Rc<T>
    where
        T: PartialEq,
    {
        self.get_or_compute_eq((), compute)
    }

    /// Like [`get_or_compute`](Self::get_or_compute), but when recomputed to a value equal to the
    /// previously cached one, reuses the existing `Rc<T>` allocation instead of allocating a new
    /// one.
    ///
    /// Upstream tracked reads are still forwarded to any enclosing `region` or `Derived` scope so
    /// pull-based outer consumers never pin to a stale output. The equality comparison runs with
    /// tracked read recording paused so nested `Tracked` fields inside the soon-to-be-discarded
    /// value do not attach spurious dependencies to an enclosing scope.
    pub fn get_or_compute_eq(&self, key: impl Hash, compute: impl FnOnce() -> T) -> Rc<T>
    where
        T: PartialEq,
    {
        self.compute_entry(key, compute, |prev, next| {
            let _paused = crate::tracked::Paused::new();
            prev == next
        })
    }

    #[expect(clippy::expect_used, reason = "re-entrancy is a programming error and must unwind rather than overflow")]
    fn compute_entry(
        &self,
        key: impl Hash,
        compute: impl FnOnce() -> T,
        reuse_if_same: impl FnOnce(&T, &T) -> bool,
    ) -> Rc<T> {
        let mut hasher = rustc_hash::FxHasher::default();
        key.hash(&mut hasher);
        let key = hasher.finish();
        if let Some(entry) = self.entry.try_borrow().expect("Derived re-entered while computing").as_ref()
            && entry.key == key && !entry.reads.changed()
        {
            entry.reads.read();
            return entry.value.clone();
        }
        let mut slot = self.entry.try_borrow_mut().expect("Derived re-entered while computing");
        let (value, reads) = tracked_reads(compute);
        let (value, prev, discarded) = match &mut *slot {
            Some(entry) if reuse_if_same(&entry.value, &value) => {
                entry.key = key;
                entry.reads = reads;
                (entry.value.clone(), None, Some(value))
            }
            dst => {
                let value = Rc::new(value);
                let prev = dst.replace(Entry { key, reads, value: value.clone() });
                (value, prev, None)
            }
        };
        drop(slot);
        drop(prev);
        drop(discarded);
        value
    }
}

impl<T> Default for Derived<T> {
    fn default() -> Self { Self::new() }
}
