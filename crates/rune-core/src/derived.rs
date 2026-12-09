//! A single, owned cache entry computed from tracked state.

use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::tracked::{Reads, tracked_reads};

struct DerivedActive<'a>(&'a Cell<bool>);

impl Drop for DerivedActive<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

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
    active: Cell<bool>,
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
        Self { active: Cell::new(false), entry: RefCell::new(None) }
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
        self.compute_entry(key, compute, None)
    }

    /// Like [`get`](Self::get), but when recomputed to a value equal to the previously cached one,
    /// reuses the existing `Rc<T>` allocation instead of allocating a new one.
    ///
    /// Upstream tracked reads are still forwarded to any enclosing `region` or `Derived` scope so
    /// pull-based outer consumers never pin to a stale output. Callers wanting outer-region cutoff
    /// can compare [`Rc::ptr_eq`] or evaluate outside the region and pass the value to
    /// `region_with`. Do not read or return a freshly created `Tracked` inside `compute` whose
    /// drop would invalidate the enclosing region.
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
    /// pull-based outer consumers never pin to a stale output. The equality comparison runs outside
    /// the internal `RefCell` borrow with tracked read recording paused so nested `Tracked` fields
    /// inside a discarded value do not attach spurious dependencies and unwinding inside `eq` or
    /// `Drop` cannot collide with an active borrow. Do not read or return a freshly created
    /// `Tracked` inside `compute` whose drop would invalidate the enclosing region.
    pub fn get_or_compute_eq(&self, key: impl Hash, compute: impl FnOnce() -> T) -> Rc<T>
    where
        T: PartialEq,
    {
        self.compute_entry(key, compute, Some(PartialEq::eq))
    }

    #[expect(clippy::expect_used, reason = "re-entrancy is a programming error and must unwind rather than overflow")]
    fn compute_entry(
        &self,
        key: impl Hash,
        compute: impl FnOnce() -> T,
        eq: Option<fn(&T, &T) -> bool>,
    ) -> Rc<T> {
        let mut hasher = rustc_hash::FxHasher::default();
        key.hash(&mut hasher);
        let key = hasher.finish();
        assert!(!self.active.get(), "Derived re-entered while computing");
        let deps_to_validate = {
            let borrow = self.entry.try_borrow().expect("Derived re-entered while computing");
            match borrow.as_ref() {
                Some(entry) if entry.key == key && !entry.reads.keys_changed() => {
                    if !entry.reads.has_deps() {
                        entry.reads.read();
                        return entry.value.clone();
                    }
                    // Release `self.entry` borrow before pull-validating upstream `Selector`s so
                    // selector re-entry cannot trigger `BorrowMutError`.
                    Some(entry.reads.clone())
                }
                _ => None,
            }
        };
        if let Some(reads) = deps_to_validate {
            self.active.set(true);
            let _guard = DerivedActive(&self.active);
            if !reads.changed() {
                let borrow = self.entry.try_borrow().expect("Derived re-entered while computing");
                if let Some(entry) = borrow.as_ref()
                    && entry.key == key
                {
                    entry.reads.read();
                    return entry.value.clone();
                }
            }
        }
        let mut slot = self.entry.try_borrow_mut().expect("Derived re-entered while computing");
        let (value, reads) = tracked_reads(compute);
        if let Some(eq_fn) = eq {
            let prev_rc = slot.as_ref().map(|entry| Rc::clone(&entry.value));
            drop(slot);
            let same = prev_rc.as_ref().is_some_and(|prev| {
                let _paused = crate::tracked::Paused::new();
                eq_fn(prev, &value)
            });
            let mut slot = self.entry.try_borrow_mut().expect("Derived re-entered while computing");
            let (out, prev, discarded) = if same
                && let Some(ref kept) = prev_rc
                && let Some(entry) = slot.as_mut()
                && Rc::ptr_eq(&entry.value, kept)
            {
                entry.key = key;
                entry.reads = reads;
                (Rc::clone(kept), None, Some(value))
            } else {
                let out = Rc::new(value);
                let prev = slot.replace(Entry { key, reads, value: Rc::clone(&out) });
                (out, prev, None)
            };
            drop(slot);
            drop(prev_rc);
            drop(prev);
            drop(discarded);
            return out;
        }
        let value = Rc::new(value);
        let prev = slot.replace(Entry { key, reads, value: Rc::clone(&value) });
        drop(slot);
        drop(prev);
        value
    }
}

impl<T> Default for Derived<T> {
    fn default() -> Self { Self::new() }
}
