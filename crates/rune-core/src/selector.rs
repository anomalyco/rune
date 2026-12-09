//! [`Selector`]: canonical pull-validated computed output with equality early cutoff, dynamic
//! dependency edge refresh, per-epoch diamond validation memoization, cycle detection, and weak
//! explicit invalidation.
//!
//! For ad-hoc, call-site-supplied closures without early cutoff, use [`Derived`](crate::Derived).
//! A `Selector` always owns a repeatable `Fn() -> T` computation and maintains a **validated
//! output revision** ([`Selector::revision`]) distinct from its upstream [`Tracked`](crate::Tracked)
//! and `Selector` dependencies:
//!
//! - Enclosing [`tracked_reads`](crate::tracked_reads) scopes, outer `Selector`s, `Derived`
//!   caches, and `rune::region`s record only a weak dependency on `(selector_id, output_rev)`.
//! - Upstream dependencies validate in exact **first-read order** (short-circuiting at the first
//!   changed edge so conditional guards like `if *valid.read() { *item.read() }` stay safe).
//! - When recomputation yields a value equal to the previously cached one, the selector **refreshes
//!   its dynamic dependency edges** (dropping obsolete branches and attaching newly read inputs),
//!   reuses the existing `Rc<T>` allocation, and leaves `output_rev` unchanged so downstream
//!   consumers skip recomputation (early cutoff).
//! - Each validated selector caches the reactive mutation epoch at which its inputs were verified,
//!   preventing exponential re-walks on deep layered diamond graphs.
//! - No `RefCell` borrow is ever held across upstream validation, `compute`, `eq`, or `Drop` of
//!   replaced/discarded values. Direct, mutual, and dynamic-branch cycles unwind with a clear
//!   cycle chain diagnostic and restore the prior cached entry and `dirty` latch.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::tracked::{
    Paused, PullDep, ReadScope, Reads, RecordedDep, bump_epoch, current_epoch, is_recording,
    record_dep,
};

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

struct Entry<T> {
    reads: Reads,
    value: Rc<T>,
}

/// Explicit evaluation state machine for a [`Selector`].
///
/// The `RefCell` holding `EvalState` is borrowed only for constant-time swaps; user closures,
/// upstream validation, equality checks, and value drops always run unborrowed.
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
    /// Reactive mutation epoch `(local_write_epoch, global_drop_epoch)` when `Valid` was last proven clean.
    verified_epoch: Cell<(u64, u64)>,
    output_rev: Cell<u64>,
    evaluations: Cell<u64>,
    validations: Cell<u64>,
    cutoffs: Cell<u64>,
    source: ComputedSource<T>,
    state: RefCell<EvalState<T>>,
}

impl<T> Drop for SelectorInner<T> {
    fn drop(&mut self) {
        // Ensure any downstream selector that cached `verified_epoch` re-checks dropped weak edges.
        bump_epoch();
    }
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
    #[inline]
    fn stamp_verified(&self, epoch_at_start: (u64, u64)) {
        if !self.dirty.get() && epoch_at_start.0 != 0 && current_epoch() == epoch_at_start {
            self.verified_epoch.set(epoch_at_start);
        } else {
            self.verified_epoch.set((0, 0));
        }
    }

    fn recompute_with_guard(&self, mut guard: ActiveGuard<'_, T>) -> (Rc<T>, bool) {
        // Clear `dirty` before running `compute` so an explicit invalidation requested during
        // computation stays set for the next pull instead of being wiped out.
        self.dirty.set(false);
        let epoch_at_start = current_epoch();
        let scope = ReadScope::new();
        let value = (self.source.compute)();
        let reads = scope.finish_reads();
        self.evaluations.set(self.evaluations.get().wrapping_add(1));

        let same = guard.prev.as_ref().is_some_and(|prev| {
            let _paused = Paused::new();
            (self.source.eq)(&prev.value, &value)
        });

        if same && let Some(mut prev) = guard.prev.take() {
            // Always replace dynamic dependency edges even on equality cutoff so switched
            // conditional branches drop obsolete inputs and attach newly read inputs.
            prev.reads = reads;
            let kept = Rc::clone(&prev.value);
            self.cutoffs.set(self.cutoffs.get().wrapping_add(1));
            self.stamp_verified(epoch_at_start);
            drop(guard.finish(EvalState::Valid(prev)));
            drop(value);
            return (kept, false);
        }

        let out = Rc::new(value);
        let Some(next_rev) = self.output_rev.get().checked_add(1) else {
            panic!("Selector output revision counter exhausted");
        };
        self.output_rev.set(next_rev);
        self.stamp_verified(epoch_at_start);
        let old = guard.finish(EvalState::Valid(Entry {
            reads,
            value: Rc::clone(&out),
        }));
        drop(old);
        (out, true)
    }

    fn eval(&self) -> (Rc<T>, bool) {
        let now = current_epoch();
        if !self.dirty.get() && now.0 != 0 && self.verified_epoch.get() == now {
            let slot = self.state.borrow();
            match &*slot {
                EvalState::Valid(entry) => return (Rc::clone(&entry.value), false),
                EvalState::Active => {
                    drop(slot);
                    panic_cycle(self.id, self.label.as_deref());
                }
                EvalState::Empty => {}
            }
        }
        let mut guard = ActiveGuard::enter(self);
        if !self.dirty.get() && let Some(entry) = guard.prev.as_ref() {
            self.validations.set(self.validations.get().wrapping_add(1));
            if !entry.reads.changed() {
                self.stamp_verified(now);
                let Some(entry) = guard.prev.take() else {
                    unreachable!("checked Some above");
                };
                let value = Rc::clone(&entry.value);
                drop(guard.finish(EvalState::Valid(entry)));
                return (value, false);
            }
        }
        self.recompute_with_guard(guard)
    }
}

impl<T: 'static> PullDep for SelectorInner<T> {
    fn validated_rev(&self) -> Option<u64> {
        let now = current_epoch();
        if !self.dirty.get() && now.0 != 0 && self.verified_epoch.get() == now {
            let slot = self.state.borrow();
            return match &*slot {
                EvalState::Valid(_) => Some(self.output_rev.get()),
                EvalState::Empty => None,
                EvalState::Active => {
                    drop(slot);
                    panic_cycle(self.id, self.label.as_deref());
                }
            };
        }
        let guard = ActiveGuard::enter(self);
        let Some(entry) = guard.prev.as_ref() else {
            guard.restore();
            return None;
        };
        if !self.dirty.get() {
            self.validations.set(self.validations.get().wrapping_add(1));
            if !entry.reads.changed() {
                self.stamp_verified(now);
                let rev = self.output_rev.get();
                guard.restore();
                return Some(rev);
            }
        }
        drop(self.recompute_with_guard(guard));
        Some(self.output_rev.get())
    }
}

trait InvalidateTarget {
    fn invalidate_target(&self);
}

impl<T> InvalidateTarget for SelectorInner<T> {
    fn invalidate_target(&self) {
        self.dirty.set(true);
        self.verified_epoch.set((0, 0));
        bump_epoch();
    }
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

/// Pull-validated computed output with equality early cutoff and dynamic dependency refresh.
///
/// Confined to the UI thread (`!Send + !Sync`), just like [`Derived`](crate::Derived) and
/// [`Tracked`](crate::Tracked) versions. Cloning a `Selector` shares the same underlying cell;
/// use [`Selector::invalidator`] for a non-owning weak invalidation handle.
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
    fn with_parts(label: Option<Rc<str>>, source: ComputedSource<T>) -> Self {
        let id = NEXT_SELECTOR_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            inner: Rc::new(SelectorInner {
                id,
                label,
                dirty: Cell::new(false),
                verified_epoch: Cell::new((0, 0)),
                output_rev: Cell::new(0),
                evaluations: Cell::new(0),
                validations: Cell::new(0),
                cutoffs: Cell::new(0),
                source,
                state: RefCell::new(EvalState::Empty),
            }),
        }
    }

    /// Creates a pull-validated selector owning a repeatable computation with `PartialEq` early cutoff.
    pub fn computed(compute: impl Fn() -> T + 'static) -> Self
    where
        T: PartialEq,
    {
        Self::with_parts(
            None,
            ComputedSource {
                compute: Box::new(compute),
                eq: PartialEq::eq,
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
            ComputedSource {
                compute: Box::new(compute),
                eq: PartialEq::eq,
            },
        )
    }

    /// Creates a pull-validated selector using a custom equality predicate `eq` for early cutoff.
    pub fn computed_with_eq(compute: impl Fn() -> T + 'static, eq: fn(&T, &T) -> bool) -> Self {
        Self::with_parts(
            None,
            ComputedSource {
                compute: Box::new(compute),
                eq,
            },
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

    /// Optional diagnostic label supplied to [`computed_named`](Self::computed_named).
    #[inline]
    pub fn label(&self) -> Option<&str> {
        self.inner.label.as_deref()
    }

    /// Validated output revision: `0` before the first evaluation, `1` after the first, and
    /// incremented only when recomputation produces a different value (or [`clear`](Self::clear)
    /// evicts a cached value).
    #[inline]
    pub fn revision(&self) -> u64 {
        self.inner.output_rev.get()
    }

    /// Number of times `compute` has executed for this selector.
    #[inline]
    pub fn evaluations(&self) -> u64 {
        self.inner.evaluations.get()
    }

    /// Number of full dependency-list validation walks executed (excluding O(1) epoch hits).
    #[inline]
    pub fn validations(&self) -> u64 {
        self.inner.validations.get()
    }

    /// Number of recomputations that matched the previous value and cut off revision propagation.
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
        self.inner.invalidate_target();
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
        self.inner.verified_epoch.set((0, 0));
        bump_epoch();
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
    /// Pull-validates upstream selectors in first-read order as needed without invoking this
    /// selector's own compute function. Panics with a cycle diagnostic if called recursively.
    pub fn is_dirty(&self) -> bool {
        let now = current_epoch();
        if !self.inner.dirty.get() && now.0 != 0 && self.inner.verified_epoch.get() == now {
            let slot = self.inner.state.borrow();
            return match &*slot {
                EvalState::Valid(_) => false,
                EvalState::Empty => true,
                EvalState::Active => {
                    drop(slot);
                    panic_cycle(self.inner.id, self.inner.label.as_deref());
                }
            };
        }
        let guard = ActiveGuard::enter(&self.inner);
        let dirty = self.inner.dirty.get()
            || match guard.prev.as_ref() {
                None => true,
                Some(entry) => {
                    self.inner
                        .validations
                        .set(self.inner.validations.get().wrapping_add(1));
                    let changed = entry.reads.changed();
                    if !changed {
                        self.inner.stamp_verified(now);
                    }
                    changed
                }
            };
        guard.restore();
        dirty
    }

    #[inline]
    fn record_output(&self) {
        if is_recording() {
            let weak: Weak<SelectorInner<T>> = Rc::downgrade(&self.inner);
            record_dep(RecordedDep::new(self.inner.id, self.inner.output_rev.get(), weak));
        }
    }

    /// Pull-validates and returns this selector's output, recording its validated output revision
    /// when evaluated inside a recording scope.
    pub fn read(&self) -> Rc<T> {
        let (out, _) = self.inner.eval();
        self.record_output();
        out
    }

    /// Pull-validates this selector without recording a read in any enclosing scope. Returns
    /// `true` iff [`revision`](Self::revision) advanced.
    pub fn revalidate(&self) -> bool {
        self.inner.eval().1
    }
}

#[cfg(test)]
#[path = "selector_tests.rs"]
mod tests;