//! [`Selector`]: pull-validated derived output with equality early cutoff, dynamic dependency edge
//! refresh, cycle detection, and explicit invalidation.
//!
//! Unlike [`Derived::get_eq`](crate::Derived::get_eq), which forwards raw upstream
//! [`Tracked`](crate::Tracked) reads directly to enclosing scopes, a `Selector` tracks a
//! **validated output revision** distinct from its upstream dependency reads:
//!
//! - When constructed with [`Selector::computed`] (an owned repeatable computation), enclosing
//!   [`tracked_reads`](crate::tracked_reads) scopes, outer `Selector`s, and `rune::region`s record
//!   only a weak dependency on `(selector_id, key, output_rev)`. When checked later, the selector
//!   pull-validates on demand: if recomputation produces a value equal to the previously cached
//!   one, it **refreshes its dynamic dependency edges** (so switched conditional branches never go
//!   stale or keep obsolete inputs alive), retains the existing `Rc<T>` allocation, and leaves
//!   `output_rev` unchanged so downstream consumers skip recomputation (early cutoff).
//! - When constructed with [`Selector::new`] (an ad-hoc selector stored directly on app state `&S`
//!   and fed a closure at the call site), validating it via [`Selector::validate`] or
//!   [`Selector::get`] updates its dynamic dependency edges and keeps `output_rev` unchanged on
//!   equal output so enclosing consumers hit early cutoff. If an upstream dependency changed and
//!   the ad-hoc selector has not yet been re-validated, downstream checks conservatively report
//!   dirty so no observer can ever pin to a stale output.
//!
//! No `RefCell` borrow is ever held across user computation, equality comparison, upstream
//! pull-validation, or `Drop` of replaced/discarded values. Direct, mutual, and dynamic-branch
//! recursive evaluation unwinds with a clear cycle diagnostic without `BorrowMutError`.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::tracked::{Paused, PullDep, ReadScope, Reads, RecordedDep, record_dep};

static NEXT_SELECTOR_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// Active evaluation/validation stack on this thread, for rich cycle diagnostics.
    static ACTIVE_STACK: RefCell<Vec<(u64, Option<Rc<str>>)>> = const { RefCell::new(Vec::new()) };
}

fn push_active(id: u64, label: Option<Rc<str>>) {
    ACTIVE_STACK
        .try_with(|s| s.borrow_mut().push((id, label)))
        .ok();
}

fn pop_active(id: u64) {
    ACTIVE_STACK
        .try_with(|s| {
            let mut stack = s.borrow_mut();
            if stack.last().is_some_and(|&(top, _)| top == id) {
                stack.pop();
            } else if let Some(pos) = stack.iter().rposition(|&(entry, _)| entry == id) {
                stack.remove(pos);
            }
        })
        .ok();
}

fn format_node(id: u64, label: Option<&str>) -> String {
    match label {
        Some(name) => format!("{name} (#{id})"),
        None => format!("#{id}"),
    }
}

#[cold]
#[inline(never)]
fn panic_cycle(id: u64, label: Option<&str>) -> ! {
    let current = format_node(id, label);
    let chain = ACTIVE_STACK
        .try_with(|s| {
            let stack = s.borrow();
            let start = stack.iter().position(|&(entry, _)| entry == id).unwrap_or(0);
            let mut parts: Vec<String> = stack[start..]
                .iter()
                .map(|(entry_id, entry_label)| format_node(*entry_id, entry_label.as_deref()))
                .collect();
            parts.push(current.clone());
            parts.join(" -> ")
        })
        .unwrap_or_else(|_| format!("{current} -> {current}"));
    panic!("Selector cycle detected: {chain}");
}

#[inline]
fn hash_key(key: &impl Hash) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    key.hash(&mut hasher);
    hasher.finish()
}

struct Entry<T> {
    key: u64,
    reads: Reads,
    value: Rc<T>,
}

/// Explicit evaluation state machine for a [`Selector`].
///
/// The `RefCell` holding `EvalState` is borrowed only for constant-time state swaps; user
/// closures, upstream `reads.changed()` checks, equality comparisons, and value drops always run
/// while the state is unborrowed (`EvalState::Active` during evaluation/validation, or already
/// replaced with `EvalState::Valid` before dropping old/discarded values).
enum EvalState<T> {
    Empty,
    Active,
    Valid(Entry<T>),
}

struct ComputedSource<T> {
    compute: Box<dyn Fn() -> T>,
    eq: fn(&T, &T) -> bool,
}

struct SelectorInner<T> {
    id: u64,
    label: Option<Rc<str>>,
    dirty: Cell<bool>,
    output_rev: Cell<u64>,
    evaluations: Cell<u64>,
    cutoffs: Cell<u64>,
    source: Option<ComputedSource<T>>,
    state: RefCell<EvalState<T>>,
}

/// Restores `prev` and `was_dirty` and pops `ACTIVE_STACK` if validation, compute, or `eq` unwinds.
struct ActiveGuard<'a, T> {
    inner: &'a SelectorInner<T>,
    prev: Option<Entry<T>>,
    was_dirty: bool,
    committed: bool,
}

impl<'a, T> ActiveGuard<'a, T> {
    fn enter(inner: &'a SelectorInner<T>) -> Self {
        let prev = {
            let mut slot = inner.state.borrow_mut();
            match std::mem::replace(&mut *slot, EvalState::Active) {
                EvalState::Empty => None,
                EvalState::Valid(entry) => Some(entry),
                EvalState::Active => {
                    drop(slot);
                    panic_cycle(inner.id, inner.label.as_deref());
                }
            }
        };
        let was_dirty = inner.dirty.get();
        push_active(inner.id, inner.label.clone());
        Self { inner, prev, was_dirty, committed: false }
    }

    fn finish(mut self, next: EvalState<T>) -> Option<Entry<T>> {
        self.committed = true;
        {
            let mut slot = self.inner.state.borrow_mut();
            *slot = next;
        }
        let prev = self.prev.take();
        drop(self);
        prev
    }

    fn restore(mut self) {
        self.committed = true;
        let next = match self.prev.take() {
            Some(entry) => EvalState::Valid(entry),
            None => EvalState::Empty,
        };
        {
            let mut slot = self.inner.state.borrow_mut();
            *slot = next;
        }
        drop(self);
    }
}

impl<T> Drop for ActiveGuard<'_, T> {
    fn drop(&mut self) {
        pop_active(self.inner.id);
        if !self.committed {
            if self.was_dirty {
                self.inner.dirty.set(true);
            }
            let next = match self.prev.take() {
                Some(entry) => EvalState::Valid(entry),
                None => EvalState::Empty,
            };
            if let Ok(mut slot) = self.inner.state.try_borrow_mut() {
                *slot = next;
            }
        }
    }
}

impl<T> SelectorInner<T> {
    fn recompute_with_guard(
        &self,
        mut guard: ActiveGuard<'_, T>,
        key: u64,
        compute: impl FnOnce() -> T,
        eq: fn(&T, &T) -> bool,
    ) -> (Rc<T>, bool) {
        // Clear `dirty` before running `compute` so an explicit invalidation requested during
        // computation is preserved for the next pull instead of being wiped out.
        self.dirty.set(false);
        let scope = ReadScope::new();
        let value = compute();
        let reads = scope.finish_reads();
        self.evaluations.set(self.evaluations.get().wrapping_add(1));

        let same = guard.prev.as_ref().is_some_and(|prev| {
            let _paused = Paused::new();
            eq(&prev.value, &value)
        });

        if same && let Some(mut prev) = guard.prev.take() {
            // Always replace dynamic dependency edges even on equality cutoff so switched
            // conditional branches drop obsolete inputs and attach newly read inputs.
            prev.key = key;
            prev.reads = reads;
            let kept = Rc::clone(&prev.value);
            self.cutoffs.set(self.cutoffs.get().wrapping_add(1));
            drop(guard.finish(EvalState::Valid(prev)));
            drop(value);
            return (kept, false);
        }

        let out = Rc::new(value);
        let Some(next_rev) = self.output_rev.get().checked_add(1) else {
            panic!("Selector output revision counter exhausted");
        };
        self.output_rev.set(next_rev);
        let old = guard.finish(EvalState::Valid(Entry {
            key,
            reads,
            value: Rc::clone(&out),
        }));
        drop(old);
        (out, true)
    }

    fn eval_entry(
        &self,
        key: u64,
        compute: impl FnOnce() -> T,
        eq: fn(&T, &T) -> bool,
    ) -> (Rc<T>, bool) {
        let mut guard = ActiveGuard::enter(self);
        let unchanged = !self.dirty.get()
            && guard.prev.as_ref().is_some_and(|e| e.key == key && !e.reads.changed());
        if unchanged && let Some(entry) = guard.prev.take() {
            let value = Rc::clone(&entry.value);
            drop(guard.finish(EvalState::Valid(entry)));
            return (value, false);
        }
        self.recompute_with_guard(guard, key, compute, eq)
    }
}

impl<T: 'static> PullDep for SelectorInner<T> {
    fn validated_rev(&self, expected_key: u64) -> Option<u64> {
        let guard = ActiveGuard::enter(self);
        let Some(entry) = guard.prev.as_ref() else {
            guard.restore();
            return None;
        };
        if entry.key != expected_key {
            guard.restore();
            return None;
        }
        if !self.dirty.get() && !entry.reads.changed() {
            let rev = self.output_rev.get();
            guard.restore();
            return Some(rev);
        }
        if let Some(source) = &self.source
            && expected_key == hash_key(&())
        {
            drop(self.recompute_with_guard(guard, expected_key, || (source.compute)(), source.eq));
            return Some(self.output_rev.get());
        }
        // Unvalidated ad-hoc selector with changed upstream reads or explicit invalidation:
        // conservatively report dirty so downstream scopes never pin to a stale output.
        guard.restore();
        None
    }
}

trait InvalidateTarget {
    fn invalidate_target(&self);
}

impl<T> InvalidateTarget for SelectorInner<T> {
    fn invalidate_target(&self) {
        self.dirty.set(true);
    }
}

/// A weak, type-erased invalidation handle for a [`Selector`].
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

/// Pull-validated derived output with equality early cutoff and dynamic dependency refresh.
///
/// Confined to the UI thread (`!Send + !Sync`), just like [`Derived`](crate::Derived) and
/// [`Tracked`](crate::Tracked) versions. Cloning a `Selector` shares the same underlying cache
/// cell; use [`Selector::invalidator`] for a non-owning weak invalidation handle.
pub struct Selector<T> {
    inner: Rc<SelectorInner<T>>,
}

impl<T> Clone for Selector<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self { inner: Rc::clone(&self.inner) }
    }
}

impl<T> fmt::Debug for Selector<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match self.inner.state.try_borrow() {
            Ok(slot) => match &*slot {
                EvalState::Empty => "empty",
                EvalState::Active => "active",
                EvalState::Valid(_) => "valid",
            },
            Err(_) => "busy",
        };
        f.debug_struct("Selector")
            .field("id", &self.inner.id)
            .field("label", &self.inner.label)
            .field("revision", &self.inner.output_rev.get())
            .field("dirty", &self.inner.dirty.get())
            .field("state", &state)
            .finish()
    }
}

impl<T: 'static> Selector<T> {
    fn with_parts(label: Option<Rc<str>>, source: Option<ComputedSource<T>>) -> Self {
        let id = NEXT_SELECTOR_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            inner: Rc::new(SelectorInner {
                id,
                label,
                dirty: Cell::new(false),
                output_rev: Cell::new(0),
                evaluations: Cell::new(0),
                cutoffs: Cell::new(0),
                source,
                state: RefCell::new(EvalState::Empty),
            }),
        }
    }

    /// Creates an empty ad-hoc selector evaluated via [`get`](Self::get),
    /// [`get_or_compute`](Self::get_or_compute), or [`validate`](Self::validate).
    pub fn new() -> Self {
        Self::with_parts(None, None)
    }

    /// Creates an empty ad-hoc selector carrying a diagnostic `label` shown in cycle messages.
    pub fn named(label: impl Into<Rc<str>>) -> Self {
        Self::with_parts(Some(label.into()), None)
    }

    /// Creates a selector owning a repeatable computation so downstream scopes can pull-validate
    /// it automatically on demand with equality early cutoff and dynamic edge refresh.
    pub fn computed(compute: impl Fn() -> T + 'static) -> Self
    where
        T: PartialEq,
    {
        Self::with_parts(
            None,
            Some(ComputedSource {
                compute: Box::new(compute),
                eq: PartialEq::eq,
            }),
        )
    }

    /// Like [`computed`](Self::computed), attaching a diagnostic `label` shown in cycle messages.
    pub fn computed_named(label: impl Into<Rc<str>>, compute: impl Fn() -> T + 'static) -> Self
    where
        T: PartialEq,
    {
        Self::with_parts(
            Some(label.into()),
            Some(ComputedSource {
                compute: Box::new(compute),
                eq: PartialEq::eq,
            }),
        )
    }

    /// Creates a repeatable selector using a custom equality predicate `eq` for early cutoff.
    pub fn computed_with_eq(compute: impl Fn() -> T + 'static, eq: fn(&T, &T) -> bool) -> Self {
        Self::with_parts(
            None,
            Some(ComputedSource {
                compute: Box::new(compute),
                eq,
            }),
        )
    }

    /// Returns `true` when `a` and `b` share the same underlying selector cell.
    #[inline]
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        Rc::ptr_eq(&a.inner, &b.inner)
    }

    /// Unique, strictly monotonic selector identifier.
    #[inline]
    pub fn id(&self) -> u64 {
        self.inner.id
    }

    /// Optional diagnostic label supplied to [`named`](Self::named) or
    /// [`computed_named`](Self::computed_named).
    #[inline]
    pub fn label(&self) -> Option<&str> {
        self.inner.label.as_deref()
    }

    /// Validated output revision: `0` before the first evaluation, `1` after the first, and
    /// incremented only when a recomputation produces a different value (or [`clear`](Self::clear)
    /// evicts a cached value).
    #[inline]
    pub fn revision(&self) -> u64 {
        self.inner.output_rev.get()
    }

    /// Number of times a compute closure has executed for this selector.
    #[inline]
    pub fn evaluations(&self) -> u64 {
        self.inner.evaluations.get()
    }

    /// Number of recomputations that matched the previous value and cut off output-revision
    /// propagation.
    #[inline]
    pub fn cutoffs(&self) -> u64 {
        self.inner.cutoffs.get()
    }

    /// Number of currently tracked upstream dependencies (`Tracked` cells plus nested `Selector`s).
    pub fn dep_count(&self) -> usize {
        match self.inner.state.try_borrow() {
            Ok(slot) => match &*slot {
                EvalState::Valid(entry) => entry.reads.len(),
                EvalState::Empty | EvalState::Active => 0,
            },
            Err(_) => 0,
        }
    }

    /// Returns the last cached output without recording a dependency or recomputing.
    pub fn peek(&self) -> Option<Rc<T>> {
        match self.inner.state.try_borrow() {
            Ok(slot) => match &*slot {
                EvalState::Valid(entry) => Some(Rc::clone(&entry.value)),
                EvalState::Empty | EvalState::Active => None,
            },
            Err(_) => None,
        }
    }

    /// Returns a weak, type-erased invalidation handle that does not keep this selector alive.
    pub fn invalidator(&self) -> SelectorInvalidator {
        let weak: Weak<SelectorInner<T>> = Rc::downgrade(&self.inner);
        SelectorInvalidator {
            id: self.inner.id,
            target: weak,
        }
    }

    /// Explicitly marks this selector's dependencies dirty without dropping the cached value.
    ///
    /// The next pull recomputes; if the new value equals the cached one, dynamic dependency edges
    /// still refresh and [`revision`](Self::revision) stays unchanged (early cutoff).
    #[inline]
    pub fn invalidate(&self) {
        self.inner.dirty.set(true);
    }

    /// Drops any cached output and dependency edges, marks the selector dirty, and increments
    /// [`revision`](Self::revision) if a value was cached so downstream observers invalidate.
    ///
    /// Panics if called re-entrantly while this selector is evaluating.
    pub fn clear(&self) {
        let old = {
            let mut slot = self.inner.state.borrow_mut();
            match std::mem::replace(&mut *slot, EvalState::Empty) {
                EvalState::Empty => None,
                EvalState::Valid(entry) => Some(entry),
                EvalState::Active => {
                    *slot = EvalState::Active;
                    drop(slot);
                    panic!(
                        "Selector {} cannot be cleared while evaluating",
                        format_node(self.inner.id, self.inner.label.as_deref())
                    );
                }
            }
        };
        self.inner.dirty.set(true);
        if let Some(entry) = old {
            let Some(next_rev) = self.inner.output_rev.get().checked_add(1) else {
                panic!("Selector output revision counter exhausted");
            };
            self.inner.output_rev.set(next_rev);
            drop(entry);
        }
    }

    /// Returns `true` when this selector has no cached value, was explicitly invalidated, or has
    /// any upstream dependency whose validated revision changed.
    ///
    /// Pull-validates upstream [`computed`](Self::computed) selectors as needed without invoking
    /// this selector's own compute function. Panics with a cycle diagnostic if called recursively.
    pub fn is_dirty(&self) -> bool {
        let guard = ActiveGuard::enter(&self.inner);
        let dirty = self.inner.dirty.get()
            || guard.prev.as_ref().is_none_or(|entry| entry.reads.changed());
        guard.restore();
        dirty
    }

    fn record_output(&self, key: u64) {
        let weak: Weak<SelectorInner<T>> = Rc::downgrade(&self.inner);
        record_dep(RecordedDep::new(
            self.inner.id,
            key,
            self.inner.output_rev.get(),
            weak,
        ));
    }

    /// Pull-validates and returns the output of a [`computed`](Self::computed) selector, recording
    /// its validated output revision in any active read scope.
    ///
    /// Panics if this selector was created without a repeatable compute function (use
    /// [`get`](Self::get) instead) or if called recursively.
    pub fn read(&self) -> Rc<T> {
        let Some(source) = &self.inner.source else {
            panic!(
                "Selector {} has no repeatable compute function; construct with Selector::computed or call get()",
                format_node(self.inner.id, self.inner.label.as_deref())
            );
        };
        let key = hash_key(&());
        let (out, _) = self.inner.eval_entry(key, || (source.compute)(), source.eq);
        self.record_output(key);
        out
    }

    /// Pull-validates a [`computed`](Self::computed) selector without recording a read in the
    /// enclosing scope. Returns `true` iff [`revision`](Self::revision) advanced.
    ///
    /// Returns `false` when called on an ad-hoc selector with no stored compute function.
    pub fn revalidate(&self) -> bool {
        let Some(source) = &self.inner.source else {
            return false;
        };
        let key = hash_key(&());
        self.inner
            .eval_entry(key, || (source.compute)(), source.eq)
            .1
    }

    /// Evaluates or reuses the cached value while all recorded upstream dependencies hold,
    /// recording this selector's validated output revision in any enclosing read scope.
    pub fn get(&self, compute: impl FnOnce() -> T) -> Rc<T>
    where
        T: PartialEq,
    {
        self.get_with_eq((), compute, PartialEq::eq)
    }

    /// Like [`get`](Self::get), also keying the cached entry by untracked input `key`.
    pub fn get_or_compute(&self, key: impl Hash, compute: impl FnOnce() -> T) -> Rc<T>
    where
        T: PartialEq,
    {
        self.get_with_eq(key, compute, PartialEq::eq)
    }

    /// Like [`get_or_compute`](Self::get_or_compute), using a custom equality predicate `eq`.
    pub fn get_with_eq(
        &self,
        key: impl Hash,
        compute: impl FnOnce() -> T,
        eq: fn(&T, &T) -> bool,
    ) -> Rc<T> {
        let key_hash = hash_key(&key);
        let (out, _) = self.inner.eval_entry(key_hash, compute, eq);
        self.record_output(key_hash);
        out
    }

    /// Pull-validates this selector against its tracked dependencies without recording a read in
    /// any enclosing scope. Returns `true` iff [`revision`](Self::revision) advanced.
    ///
    /// Refreshes dynamic dependency edges even when recomputation equals the previous output, so
    /// downstream scopes that read this selector see an unchanged output revision (early cutoff).
    pub fn validate(&self, compute: impl FnOnce() -> T) -> bool
    where
        T: PartialEq,
    {
        self.validate_or_compute((), compute)
    }

    /// Like [`validate`](Self::validate), also keying the cached entry by untracked input `key`.
    pub fn validate_or_compute(&self, key: impl Hash, compute: impl FnOnce() -> T) -> bool
    where
        T: PartialEq,
    {
        self.inner.eval_entry(hash_key(&key), compute, PartialEq::eq).1
    }
}

impl<T: 'static> Default for Selector<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "selector_tests.rs"]
mod tests;