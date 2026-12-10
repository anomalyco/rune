//! [`Selector`]: canonical cached computed output with optional equality early cutoff, dynamic
//! dependency edge refresh, per-epoch diamond validation memoization, cycle detection, and weak
//! explicit invalidation.
//!
//! `Selector<T>` serves both reactive computed-value contracts with one type:
//!
//! - **Owned repeatable selectors** ([`Selector::computed`], [`Selector::computed_named`],
//!   [`Selector::computed_with_eq`], [`Selector::computed_always`]): own a repeatable `Fn() -> T`
//!   closure and evaluate via [`Selector::read`] / [`Selector::revalidate`]. Downstream observers
//!   pull-validate on demand and cut off outer rebuilds whenever output compares equal while still
//!   refreshing switched dynamic dependency edges.
//! - **Ad-hoc / call-site selectors** ([`Selector::new`], [`Default`]): `const`-constructible with
//!   zero cold heap allocation, evaluated with a borrowed `FnOnce() -> T` closure and optional
//!   hashed key via [`Selector::get`], [`Selector::get_or_compute`], [`Selector::get_eq`],
//!   [`Selector::get_or_compute_eq`], [`Selector::get_with_eq`], and
//!   [`Selector::get_or_compute_with_eq`]. Enclosing recording scopes record a weak dependency on
//!   `(selector_id, output_rev)`: if revalidated to an equal output (under the same key) before
//!   the observer checks, the observer cuts off; otherwise an un-revalidated input change reports
//!   conservatively dirty so the observer rebuilds and never pins stale.
//!
//! ```
//! use rune_core::{Selector, Tracked};
//!
//! let cache = Selector::new();
//! let mut names = Tracked::new(vec!["Ada", "Grace"]);
//! let first = cache.get(|| names.join(", "));
//! let same = cache.get(|| panic!("unchanged inputs"));
//! assert!(std::rc::Rc::ptr_eq(&first, &same));
//! names.push("Linus");
//! assert_eq!(&*cache.get(|| names.join(", ")), "Ada, Grace, Linus");
//! let sep = " / ";
//! let joined = cache.get_or_compute(sep, || names.join(sep));
//! assert_eq!(&*joined, "Ada / Grace / Linus");
//! ```

use std::cell::OnceCell;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};

use crate::tracked::{RecordedDep, bump_epoch, current_epoch, is_recording, record_dep};

mod inner;

use inner::{
    ActiveGuard, EvalState, InvalidateTarget, SelectorInner, Source, format_node, panic_cycle,
};

#[inline]
fn hash_key(key: impl Hash) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    key.hash(&mut hasher);
    hasher.finish()
}

/// Non-generic so every `Selector<T>` shares one copy of the formatting.
#[cold]
#[inline(never)]
#[track_caller]
fn panic_clear_while_evaluating(id: u64, label: Option<&str>) -> ! {
    panic!("Selector {} cannot be cleared while evaluating", format_node(id, label));
}

/// Non-generic so every `Selector<T>` shares one copy of the formatting.
#[cold]
#[inline(never)]
#[track_caller]
fn panic_not_computed(method: &str) -> ! {
    panic!("Selector::{method} requires Selector::computed*; use get / get_or_compute on Selector::new()");
}

/// Weak, type-erased invalidation handle for a [`Selector`].
///
/// Cloning or holding a `SelectorInvalidator` never keeps its owning [`Selector`] alive. Calling
/// [`invalidate`](Self::invalidate) after the owning selector drops is a harmless no-op returning
/// `false`.
#[derive(Clone)]
pub struct SelectorInvalidator {
    id: u64,
    target: Weak<dyn InvalidateTarget>,
}

impl SelectorInvalidator {
    /// Marks the target [`Selector`] explicitly dirty without dropping its cached output, so the
    /// next pull recomputes while preserving equality early cutoff and dynamic edge refresh.
    ///
    /// Returns `true` if the selector is still alive, or `false` if it has been dropped.
    #[inline]
    pub fn invalidate(&self) -> bool {
        let Some(target) = self.target.upgrade() else {
            return false;
        };
        target.invalidate_target();
        true
    }

    /// Whether the target [`Selector`] is still alive.
    #[inline]
    pub fn is_alive(&self) -> bool {
        self.target.strong_count() > 0
    }

    /// Unique monotonic id of the target [`Selector`] (matches [`Selector::id`]).
    #[inline]
    pub fn id(&self) -> u64 {
        self.id
    }
}

impl fmt::Debug for SelectorInvalidator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SelectorInvalidator")
            .field("id", &self.id)
            .field("alive", &self.is_alive())
            .finish()
    }
}

/// Cached, reactive computed output supporting both owned pull-validated selectors
/// ([`Selector::computed`]) and `const`-constructible ad-hoc keyed caches ([`Selector::new`]).
///
/// Confined to the UI thread (`!Send + !Sync`), just like [`Tracked`](crate::Tracked) versions.
/// Cloning a `Selector` shares the same underlying cell; use [`Selector::invalidator`] for a
/// non-owning weak invalidation handle.
pub struct Selector<T> {
    inner: OnceCell<Rc<SelectorInner<T>>>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Selector<u8>>() == std::mem::size_of::<usize>());

impl<T> Selector<T> {
    /// An empty ad-hoc cache. No computation or heap allocation happens until first use.
    pub const fn new() -> Self {
        Self {
            inner: OnceCell::new(),
        }
    }

    #[inline]
    fn ensure_inner(&self) -> &Rc<SelectorInner<T>> {
        self.inner
            .get_or_init(|| SelectorInner::new(None, Source::AdHoc))
    }
}

impl<T> Default for Selector<T> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Clone for Selector<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            inner: OnceCell::from(Rc::clone(self.ensure_inner())),
        }
    }
}

impl<T> fmt::Debug for Selector<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some(inner) = self.inner.get() else {
            return f
                .debug_struct("Selector")
                .field("id", &0u64)
                .field("label", &None::<&str>)
                .field("revision", &0u64)
                .field("dirty", &false)
                .field("state", &"empty")
                .finish();
        };
        let state = match inner.state.try_borrow() {
            Ok(slot) => match &*slot {
                EvalState::Empty => "empty",
                EvalState::Active => "active",
                EvalState::Valid(_) => "valid",
            },
            Err(_) => "busy",
        };
        f.debug_struct("Selector")
            .field("id", &inner.id)
            .field("label", &inner.label)
            .field("revision", &inner.output_rev.get())
            .field("dirty", &inner.dirty.get())
            .field("state", &state)
            .finish()
    }
}

impl<T: 'static> Selector<T> {
    fn with_parts(label: Option<Rc<str>>, source: Source<T>) -> Self {
        Self {
            inner: OnceCell::from(SelectorInner::new(label, source)),
        }
    }

    /// Creates a pull-validated selector owning a repeatable computation with `PartialEq` early cutoff.
    pub fn computed(compute: impl Fn() -> T + 'static) -> Self
    where
        T: PartialEq,
    {
        Self::with_parts(
            None,
            Source::Computed {
                compute: Box::new(compute),
                eq: Some(PartialEq::eq),
            },
        )
    }

    /// Like [`computed`](Self::computed), attaching a diagnostic `label` shown in cycle messages.
    pub fn computed_named(label: impl Into<Rc<str>>, compute: impl Fn() -> T + 'static) -> Self
    where
        T: PartialEq,
    {
        Self::with_parts(
            Some(label.into()),
            Source::Computed {
                compute: Box::new(compute),
                eq: Some(PartialEq::eq),
            },
        )
    }

    /// Creates a pull-validated selector using a custom equality predicate `eq` for early cutoff.
    pub fn computed_with_eq(compute: impl Fn() -> T + 'static, eq: fn(&T, &T) -> bool) -> Self {
        Self::with_parts(
            None,
            Source::Computed {
                compute: Box::new(compute),
                eq: Some(eq),
            },
        )
    }

    /// Creates a pull-validated selector with no equality check (always advances [`revision`](Self::revision)
    /// when recomputed). Works for types that do not implement `PartialEq`.
    pub fn computed_always(compute: impl Fn() -> T + 'static) -> Self {
        Self::with_parts(
            None,
            Source::Computed {
                compute: Box::new(compute),
                eq: None,
            },
        )
    }

    /// Returns `true` when `a` and `b` share the same underlying selector cell.
    #[inline]
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        match (a.inner.get(), b.inner.get()) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => std::ptr::eq(a, b),
            _ => false,
        }
    }

    /// Unique, strictly monotonic selector identifier.
    #[inline]
    pub fn id(&self) -> u64 {
        self.ensure_inner().id
    }

    /// Optional diagnostic label supplied to [`computed_named`](Self::computed_named).
    #[inline]
    pub fn label(&self) -> Option<&str> {
        self.inner.get().and_then(|inner| inner.label.as_deref())
    }

    /// Validated output revision: `0` before the first evaluation, `1` after the first, and
    /// incremented whenever recomputation produces a different value, switches an ad-hoc key, or
    /// [`clear`](Self::clear) evicts a cached value.
    #[inline]
    pub fn revision(&self) -> u64 {
        self.inner.get().map_or(0, |inner| inner.output_rev.get())
    }

    /// Number of times `compute` has executed for this selector.
    #[inline]
    pub fn evaluations(&self) -> u64 {
        self.inner.get().map_or(0, |inner| inner.evaluations.get())
    }

    /// Number of full dependency-list validation walks executed (excluding O(1) epoch hits).
    #[inline]
    pub fn validations(&self) -> u64 {
        self.inner.get().map_or(0, |inner| inner.validations.get())
    }

    /// Number of recomputations that matched the previous value and cut off revision propagation.
    #[inline]
    pub fn cutoffs(&self) -> u64 {
        self.inner.get().map_or(0, |inner| inner.cutoffs.get())
    }

    /// Number of currently tracked upstream dependencies (`Tracked` cells plus nested `Selector`s).
    pub fn dep_count(&self) -> usize {
        let Some(inner) = self.inner.get() else {
            return 0;
        };
        match inner.state.try_borrow() {
            Ok(slot) => match &*slot {
                EvalState::Valid(entry) => entry.reads.len(),
                EvalState::Empty | EvalState::Active => 0,
            },
            Err(_) => 0,
        }
    }

    /// Returns the last cached output without recording a dependency or recomputing.
    pub fn peek(&self) -> Option<Rc<T>> {
        let inner = self.inner.get()?;
        match inner.state.try_borrow() {
            Ok(slot) => match &*slot {
                EvalState::Valid(entry) => Some(Rc::clone(&entry.value)),
                EvalState::Empty | EvalState::Active => None,
            },
            Err(_) => None,
        }
    }

    /// Returns a weak, type-erased invalidation handle that does not keep this selector alive.
    pub fn invalidator(&self) -> SelectorInvalidator {
        let inner = self.ensure_inner();
        let weak: Weak<SelectorInner<T>> = Rc::downgrade(inner);
        SelectorInvalidator {
            id: inner.id,
            target: weak,
        }
    }

    /// Explicitly marks this selector's dependencies dirty without dropping the cached value.
    ///
    /// The next pull recomputes; if the new value equals the cached one (under the same key),
    /// dynamic dependency edges still refresh and [`revision`](Self::revision) stays unchanged.
    #[inline]
    pub fn invalidate(&self) {
        if let Some(inner) = self.inner.get() {
            inner.invalidate_target();
        }
    }

    /// Drops any cached output and dependency edges, marks the selector dirty, and increments
    /// [`revision`](Self::revision) if a value was cached so downstream observers invalidate.
    ///
    /// Panics if called re-entrantly while this selector is evaluating.
    pub fn clear(&self) {
        let Some(inner) = self.inner.get() else {
            return;
        };
        let old = {
            let mut slot = inner.state.borrow_mut();
            match std::mem::replace(&mut *slot, EvalState::Empty) {
                EvalState::Empty => None,
                EvalState::Valid(entry) => Some(entry),
                EvalState::Active => {
                    *slot = EvalState::Active;
                    drop(slot);
                    panic_clear_while_evaluating(inner.id, inner.label.as_deref());
                }
            }
        };
        inner.dirty.set(true);
        inner.verified_epoch.set((0, 0));
        bump_epoch();
        if let Some(entry) = old {
            inner.advance_output_rev();
            drop(entry);
        }
    }

    /// Returns `true` when this selector has no cached value, was explicitly invalidated, or has
    /// any upstream dependency whose validated revision changed.
    ///
    /// Pull-validates upstream selectors in first-read order as needed without invoking this
    /// selector's own compute function. Panics with a cycle diagnostic if called recursively.
    pub fn is_dirty(&self) -> bool {
        let Some(inner) = self.inner.get() else {
            return true;
        };
        let now = current_epoch();
        if !inner.dirty.get() && now.0 != 0 && inner.verified_epoch.get() == now {
            let slot = inner.state.borrow();
            return match &*slot {
                EvalState::Valid(_) => false,
                EvalState::Empty => true,
                EvalState::Active => {
                    drop(slot);
                    panic_cycle(inner.id, inner.label.as_deref());
                }
            };
        }
        let guard = ActiveGuard::enter(inner);
        let dirty = inner.dirty.get()
            || match guard.prev.as_ref() {
                None => true,
                Some(entry) => {
                    inner
                        .validations
                        .set(inner.validations.get().wrapping_add(1));
                    let changed = entry.reads.changed();
                    if !changed {
                        inner.stamp_verified(now, &entry.reads);
                    }
                    changed
                }
            };
        guard.restore();
        dirty
    }

    #[inline]
    fn record_output(inner: &Rc<SelectorInner<T>>) {
        if is_recording() {
            let weak: Weak<SelectorInner<T>> = Rc::downgrade(inner);
            record_dep(RecordedDep::new(inner.id, inner.output_rev.get(), weak));
        }
    }

    /// Pull-validates and returns this owned selector's output, recording its validated output
    /// revision when evaluated inside a recording scope.
    ///
    /// Panics if constructed with [`Selector::new`] / [`Default`]; use [`get`](Self::get) or
    /// [`get_or_compute`](Self::get_or_compute) on ad-hoc selectors.
    pub fn read(&self) -> Rc<T> {
        let Some(inner) = self.inner.get() else {
            panic_not_computed("read");
        };
        let (out, _) = inner.eval_computed();
        Self::record_output(inner);
        out
    }

    /// Pull-validates this owned selector without recording a read in any enclosing scope. Returns
    /// `true` iff [`revision`](Self::revision) advanced.
    ///
    /// Panics if constructed with [`Selector::new`] / [`Default`].
    pub fn revalidate(&self) -> bool {
        let Some(inner) = self.inner.get() else {
            panic_not_computed("revalidate");
        };
        inner.eval_computed().1
    }

    fn eval_adhoc(
        &self,
        key: impl Hash,
        compute: impl FnOnce() -> T,
        eq: Option<fn(&T, &T) -> bool>,
    ) -> Rc<T> {
        let inner = self.ensure_inner();
        assert!(
            matches!(inner.source, Source::AdHoc),
            "Selector::get* requires Selector::new(); use read() on Selector::computed*"
        );
        let (out, _) = inner.eval_with(hash_key(key), compute, eq);
        Self::record_output(inner);
        out
    }

    /// Reuse the cached ad-hoc value while every tracked input still holds (no `PartialEq`
    /// required; every recomputation allocates a new `Rc<T>` and advances [`revision`](Self::revision)).
    pub fn get(&self, compute: impl FnOnce() -> T) -> Rc<T> {
        self.eval_adhoc((), compute, None)
    }

    /// Reuse the cached ad-hoc value while `key` and every tracked input still hold (no `PartialEq`
    /// required). The closure may borrow local data at the call site.
    pub fn get_or_compute(&self, key: impl Hash, compute: impl FnOnce() -> T) -> Rc<T> {
        self.eval_adhoc(key, compute, None)
    }

    /// Like [`get`](Self::get), reusing the existing `Rc<T>` and keeping [`revision`](Self::revision)
    /// unchanged when recomputed to a `PartialEq`-equal value.
    pub fn get_eq(&self, compute: impl FnOnce() -> T) -> Rc<T>
    where
        T: PartialEq,
    {
        self.eval_adhoc((), compute, Some(PartialEq::eq))
    }

    /// Like [`get_or_compute`](Self::get_or_compute), reusing the existing `Rc<T>` when recomputed
    /// to a `PartialEq`-equal value. Preserves [`revision`](Self::revision) when `key` is unchanged
    /// and advances it when `key` switches so observers of the old key never pin stale.
    pub fn get_or_compute_eq(&self, key: impl Hash, compute: impl FnOnce() -> T) -> Rc<T>
    where
        T: PartialEq,
    {
        self.eval_adhoc(key, compute, Some(PartialEq::eq))
    }

    /// Like [`get_eq`](Self::get_eq), using a custom equality predicate `eq` (works without `PartialEq`).
    pub fn get_with_eq(&self, compute: impl FnOnce() -> T, eq: fn(&T, &T) -> bool) -> Rc<T> {
        self.eval_adhoc((), compute, Some(eq))
    }

    /// Like [`get_or_compute_eq`](Self::get_or_compute_eq), using a custom equality predicate `eq`.
    pub fn get_or_compute_with_eq(
        &self,
        key: impl Hash,
        compute: impl FnOnce() -> T,
        eq: fn(&T, &T) -> bool,
    ) -> Rc<T> {
        self.eval_adhoc(key, compute, Some(eq))
    }
}

#[cfg(test)]
#[path = "selector_tests.rs"]
mod tests;
