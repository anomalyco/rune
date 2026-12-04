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
    pub fn get_or_compute(&self, key: impl Hash, compute: impl FnOnce() -> T) -> Rc<T> {
        let mut hasher = rustc_hash::FxHasher::default();
        key.hash(&mut hasher);
        let key = hasher.finish();
        if let Some(entry) = self.entry.borrow().as_ref()
            && entry.key == key && !entry.reads.changed()
        {
            entry.reads.read();
            return entry.value.clone();
        }
        let (value, reads) = tracked_reads(compute);
        let value = Rc::new(value);
        *self.entry.borrow_mut() = Some(Entry { key, reads, value: value.clone() });
        value
    }
}

impl<T> Default for Derived<T> {
    fn default() -> Self { Self::new() }
}
