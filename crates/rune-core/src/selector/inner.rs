//! Internal evaluation state machine, cycle stack, and [`PullDep`] implementation for [`super::Selector`].

use std::cell::{Cell, RefCell};
use std::fmt::{self, Write as _};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::tracked::{
    InlineHold, InlineRev, Paused, PullDep, ReadScope, Reads, bump_epoch, current_epoch,
};

static NEXT_SELECTOR_ID: AtomicU64 = AtomicU64::new(1);

crate::tls::thread_local! {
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

struct NodeDisplay<'a>(u64, Option<&'a str>);

impl fmt::Display for NodeDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.1 {
            Some(name) => write!(f, "{name} (#{})", self.0),
            None => write!(f, "#{}", self.0),
        }
    }
}

pub(super) fn format_node(id: u64, label: Option<&str>) -> String {
    NodeDisplay(id, label).to_string()
}

#[cold]
#[inline(never)]
fn panic_cycle(id: u64, label: Option<&str>) -> ! {
    let current = NodeDisplay(id, label);
    let chain = ACTIVE_STACK
        .try_with(|s| {
            let stack = s.borrow();
            let start = stack
                .iter()
                .position(|&(entry, _)| entry == id)
                .unwrap_or(0);
            let mut out = String::with_capacity((stack.len() - start + 1).saturating_mul(24));
            for (entry_id, entry_label) in &stack[start..] {
                write!(out, "{} -> ", NodeDisplay(*entry_id, entry_label.as_deref())).ok();
            }
            write!(out, "{current}").ok();
            out
        })
        .unwrap_or_else(|_| format!("{current} -> {current}"));
    panic!("Selector cycle detected: {chain}");
}

/// Non-generic so every `Inner<T>` shares one copy of the message and formatting code.
#[cold]
#[inline(never)]
fn panic_output_rev_exhausted() -> ! {
    panic!("Selector output revision counter exhausted")
}

#[cold]
#[inline(never)]
fn panic_not_computed() -> ! {
    panic!("Selector::read/revalidate requires Selector::computed*; use get / get_or_compute on Selector::new()")
}

pub(super) struct Entry<T> {
    pub(super) key: u64,
    pub(super) reads: Reads,
    pub(super) value: Rc<T>,
}

/// Explicit evaluation state machine for a [`super::Selector`].
///
/// The `RefCell` holding `EvalState` is borrowed only for constant-time swaps; user closures,
/// upstream validation, equality checks, and value drops always run unborrowed.
pub(super) enum EvalState<T> {
    Empty,
    Active,
    Valid(Entry<T>),
}

pub(super) enum Source<T> {
    Computed {
        compute: Box<dyn Fn() -> T>,
        eq: Option<fn(&T, &T) -> bool>,
    },
    AdHoc,
}

/// Non-generic metadata and counters for a [`SelectorInner`], shared across all `T`.
pub(super) struct SelectorMeta {
    pub(super) id: u64,
    pub(super) label: Option<Rc<str>>,
    pub(super) dirty: Cell<bool>,
    /// Reactive mutation epoch `(local_selector_epoch, global_tracked_epoch)` when `Valid` was last proven clean.
    pub(super) verified_epoch: Cell<(u64, u64)>,
    pub(super) output_rev: Cell<u64>,
    pub(super) evaluations: Cell<u64>,
    pub(super) validations: Cell<u64>,
    pub(super) cutoffs: Cell<u64>,
}

struct RecomputeRun {
    epoch_at_start: (u64, u64),
    scope: ReadScope,
    same: bool,
    epoch_before_eq: Option<(u64, u64)>,
}

impl SelectorMeta {
    #[inline(never)]
    fn new(label: Option<Rc<str>>) -> Self {
        Self {
            id: NEXT_SELECTOR_ID.fetch_add(1, Ordering::Relaxed),
            label,
            dirty: Cell::new(false),
            verified_epoch: Cell::new((0, 0)),
            output_rev: Cell::new(0),
            evaluations: Cell::new(0),
            validations: Cell::new(0),
            cutoffs: Cell::new(0),
        }
    }

    #[cold]
    #[inline(never)]
    fn panic_cycle(&self) -> ! {
        panic_cycle(self.id, self.label.as_deref())
    }

    #[inline(never)]
    pub(super) fn fmt_debug(
        meta: Option<&Self>,
        state: &str,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        let (id, label, revision, dirty) = match meta {
            Some(m) => (m.id, m.label.as_deref(), m.output_rev.get(), m.dirty.get()),
            None => (0, None, 0, false),
        };
        f.debug_struct("Selector")
            .field("id", &id)
            .field("label", &label)
            .field("revision", &revision)
            .field("dirty", &dirty)
            .field("state", &state)
            .finish()
    }

    #[inline]
    fn advance_output_rev(&self) {
        let Some(next_rev) = self.output_rev.get().checked_add(1) else {
            panic_output_rev_exhausted();
        };
        self.output_rev.set(next_rev);
    }

    #[inline]
    fn is_verified_at(&self, epoch: (u64, u64)) -> bool {
        !self.dirty.get() && epoch.0 != 0 && self.verified_epoch.get() == epoch
    }

    #[inline]
    fn stamp_verified(&self, epoch_at_start: (u64, u64), reads: &Reads) {
        if !self.dirty.get()
            && epoch_at_start.0 != 0
            && current_epoch() == epoch_at_start
            && reads.all_verified_at(epoch_at_start)
        {
            self.verified_epoch.set(epoch_at_start);
        } else {
            self.verified_epoch.set((0, 0));
        }
    }

    #[inline(never)]
    fn invalidate(&self) {
        self.dirty.set(true);
        self.verified_epoch.set((0, 0));
        bump_epoch();
    }

    #[inline(never)]
    pub(super) fn finish_clear(&self, had_entry: bool) {
        self.invalidate();
        if had_entry {
            self.advance_output_rev();
        }
    }

    fn enter_active(&self) -> bool {
        let was_dirty = self.dirty.get();
        push_active(self.id, self.label.clone());
        was_dirty
    }

    fn leave_active(&self, restore_dirty: bool) {
        pop_active(self.id);
        if restore_dirty {
            self.dirty.set(true);
        }
    }

    #[inline(never)]
    fn try_validate_inline(&self, now: (u64, u64), reads: &Reads) -> bool {
        if !reads.keys_changed()
            && matches!(
                crate::tracked::check_deps_inline(reads.deps(), now),
                crate::tracked::DepsCheck::Hold
            )
        {
            self.validations.set(self.validations.get().wrapping_add(1));
            self.stamp_verified(now, reads);
            true
        } else {
            false
        }
    }

    #[inline(never)]
    fn validate_reads(&self, now: (u64, u64), reads: &Reads) -> bool {
        self.validations.set(self.validations.get().wrapping_add(1));
        if !reads.changed() {
            self.stamp_verified(now, reads);
            true
        } else {
            false
        }
    }

    #[inline(never)]
    pub(super) fn check_dirty_with(&self, now: (u64, u64), reads: Option<&Reads>) -> bool {
        self.dirty.get() || reads.is_none_or(|r| !self.validate_reads(now, r))
    }

    #[inline(never)]
    fn run_recompute(
        &self,
        prev_key_changed: bool,
        has_eq: bool,
        run: &mut dyn FnMut(bool) -> bool,
    ) -> RecomputeRun {
        // Clear `dirty` before running `compute` so an explicit invalidation requested during
        // computation stays set for the next pull instead of being wiped out.
        self.dirty.set(false);
        if prev_key_changed {
            // Advance the reactive mutation epoch before reading `epoch_at_start` so outer
            // selectors verified at the prior epoch revalidate against this key switch even with
            // zero intervening `Tracked` writes (both equal-value and unequal-value outcomes).
            bump_epoch();
        }
        let epoch_at_start = current_epoch();
        let scope = ReadScope::new();
        run(false);
        self.evaluations.set(self.evaluations.get().wrapping_add(1));
        // Evaluate `eq` under `Paused` before popping `scope` or taking `guard.prev.reads`, so an
        // unwinding comparator discards `scope` and restores `prev` with its prior reads intact.
        let mut epoch_before_eq = None;
        let same = has_eq && {
            epoch_before_eq = Some(current_epoch());
            let _paused = Paused::new();
            run(true)
        };
        RecomputeRun {
            epoch_at_start,
            scope,
            same,
            epoch_before_eq,
        }
    }

    #[inline(never)]
    fn finish_reads(&self, run: RecomputeRun, reads: &mut Reads) -> ((u64, u64), bool) {
        run.scope.finish_reads_into(reads);
        if run.epoch_before_eq.is_some_and(|before| current_epoch() != before) {
            // `finish_reads_into` snapshotted versions after `eq` ran; if any reactive input
            // changed during `eq`, force recomputation on the next pull so the older computed
            // value cannot pair with a newer snapshot.
            self.dirty.set(true);
        }
        (run.epoch_at_start, run.same)
    }

    #[inline(never)]
    fn commit_same(&self, key_changed: bool, epoch_at_start: (u64, u64), reads: &Reads) -> bool {
        let bumped = if key_changed {
            // Switching keys changes the cached dependency contract even when output compares
            // equal, so observers recorded under the previous key must revalidate.
            self.advance_output_rev();
            true
        } else {
            self.cutoffs.set(self.cutoffs.get().wrapping_add(1));
            false
        };
        self.stamp_verified(epoch_at_start, reads);
        bumped
    }

    #[inline(never)]
    fn commit_new(&self, epoch_at_start: (u64, u64), reads: &Reads) {
        self.advance_output_rev();
        self.stamp_verified(epoch_at_start, reads);
    }

    #[inline(never)]
    fn try_validated_rev_inline(
        &self,
        now: (u64, u64),
        depth: u8,
        is_computed: bool,
        reads: &Reads,
    ) -> InlineRev {
        if self.is_verified_at(now) {
            return InlineRev::Rev(self.output_rev.get());
        }
        let stale = if is_computed {
            InlineRev::NeedsPull
        } else {
            InlineRev::Empty
        };
        if self.dirty.get() {
            return stale;
        }
        if depth == 0 {
            return InlineRev::NeedsPull;
        }
        if reads.keys_changed() {
            return stale;
        }
        for dep in reads.deps() {
            match dep.try_holds_inline(now, depth - 1) {
                InlineHold::Holds => {}
                InlineHold::Missed => return stale,
                InlineHold::NeedsPull => return InlineRev::NeedsPull,
            }
        }
        self.validations.set(self.validations.get().wrapping_add(1));
        self.stamp_verified(now, reads);
        InlineRev::Rev(self.output_rev.get())
    }
}

pub(super) struct SelectorInner<T> {
    pub(super) meta: SelectorMeta,
    pub(super) source: Source<T>,
    pub(super) state: RefCell<EvalState<T>>,
}

impl<T> Drop for SelectorInner<T> {
    fn drop(&mut self) {
        // Ensure any downstream selector that cached `verified_epoch` re-checks dropped weak edges.
        bump_epoch();
    }
}

/// Restores `prev` and `was_dirty` and pops `ACTIVE_STACK` if validation, compute, or `eq` unwinds.
pub(super) struct ActiveGuard<'a, T> {
    inner: &'a SelectorInner<T>,
    pub(super) prev: Option<Entry<T>>,
    was_dirty: bool,
    committed: bool,
}

impl<'a, T> ActiveGuard<'a, T> {
    pub(super) fn enter(inner: &'a SelectorInner<T>) -> Self {
        let prev = {
            let mut slot = inner.state.borrow_mut();
            match std::mem::replace(&mut *slot, EvalState::Active) {
                EvalState::Empty => None,
                EvalState::Valid(entry) => Some(entry),
                EvalState::Active => {
                    drop(slot);
                    inner.meta.panic_cycle();
                }
            }
        };
        Self {
            inner,
            prev,
            was_dirty: inner.meta.enter_active(),
            committed: false,
        }
    }

    pub(super) fn finish(mut self, next: EvalState<T>) -> Option<Entry<T>> {
        self.committed = true;
        *self.inner.state.borrow_mut() = next;
        let prev = self.prev.take();
        drop(self);
        prev
    }

    pub(super) fn restore(mut self) {
        self.committed = true;
        let next = match self.prev.take() {
            Some(entry) => EvalState::Valid(entry),
            None => EvalState::Empty,
        };
        *self.inner.state.borrow_mut() = next;
        drop(self);
    }
}

impl<T> Drop for ActiveGuard<'_, T> {
    fn drop(&mut self) {
        self.inner.meta.leave_active(!self.committed && self.was_dirty);
        if !self.committed {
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
    pub(super) fn new(label: Option<Rc<str>>, source: Source<T>) -> Rc<Self> {
        Rc::new(Self {
            meta: SelectorMeta::new(label),
            source,
            state: RefCell::new(EvalState::Empty),
        })
    }

    pub(super) fn state_label(&self) -> &'static str {
        match self.state.try_borrow() {
            Ok(slot) => match &*slot {
                EvalState::Empty => "empty",
                EvalState::Active => "active",
                EvalState::Valid(_) => "valid",
            },
            Err(_) => "busy",
        }
    }

    pub(super) fn check_verified_fast(&self, now: (u64, u64)) -> Option<bool> {
        if !self.meta.is_verified_at(now) {
            return None;
        }
        let slot = self.state.borrow();
        match &*slot {
            EvalState::Valid(_) => Some(true),
            EvalState::Empty => Some(false),
            EvalState::Active => {
                drop(slot);
                self.meta.panic_cycle();
            }
        }
    }

    /// Runs `compute`, compares with `guard.prev` when `eq` is `Some`, and commits the entry.
    ///
    /// `pending_value` must be declared **before** `guard` in the caller so that if `eq` panics,
    /// `guard` restores the previous entry and leaves `EvalState::Active` **before** the newly
    /// computed value drops (preventing a re-entrant cycle double-panic during unwind).
    #[inline(never)]
    fn recompute_with_guard(
        &self,
        mut guard: ActiveGuard<'_, T>,
        pending_value: &mut Option<T>,
        key: u64,
        compute: &mut dyn FnMut() -> T,
        eq: Option<fn(&T, &T) -> bool>,
    ) -> (Rc<T>, bool) {
        let prev_key_changed = guard.prev.as_ref().is_some_and(|prev| prev.key != key);
        let has_eq = eq.is_some() && guard.prev.is_some();
        let run = self.meta.run_recompute(prev_key_changed, has_eq, &mut |check_eq: bool| {
            if !check_eq {
                *pending_value = Some(compute());
                false
            } else if let (Some(eq_fn), Some(prev), Some(val)) =
                (eq, guard.prev.as_ref(), pending_value.as_ref())
            {
                eq_fn(&prev.value, val)
            } else {
                false
            }
        });
        let mut reads = guard
            .prev
            .as_mut()
            .map_or_else(Reads::default, |prev| std::mem::take(&mut prev.reads));
        let (epoch_at_start, same) = self.meta.finish_reads(run, &mut reads);

        if same && let Some(mut prev) = guard.prev.take() {
            // Always replace key and dynamic dependency edges even on equality cutoff so switched
            // conditional branches drop obsolete inputs and attach newly read inputs.
            let bumped = self.meta.commit_same(prev.key != key, epoch_at_start, &reads);
            prev.key = key;
            prev.reads = reads;
            let kept = Rc::clone(&prev.value);
            drop(guard.finish(EvalState::Valid(prev)));
            drop(pending_value.take());
            return (kept, bumped);
        }

        let Some(value) = pending_value.take() else {
            unreachable!("pending_value was inserted above");
        };
        let out = Rc::new(value);
        self.meta.commit_new(epoch_at_start, &reads);
        let old = guard.finish(EvalState::Valid(Entry { key, reads, value: Rc::clone(&out) }));
        drop(old);
        (out, true)
    }

    pub(super) fn eval_computed(&self) -> (Rc<T>, bool) {
        let Source::Computed { compute, eq } = &self.source else {
            panic_not_computed();
        };
        self.eval_with(0, &mut || compute(), *eq)
    }

    #[inline(never)]
    pub(super) fn eval_with(
        &self,
        key: u64,
        compute: &mut dyn FnMut() -> T,
        eq: Option<fn(&T, &T) -> bool>,
    ) -> (Rc<T>, bool) {
        let now = current_epoch();
        if !self.meta.dirty.get() {
            let slot = self.state.borrow();
            match &*slot {
                EvalState::Valid(entry) if entry.key == key => {
                    if self.meta.is_verified_at(now)
                        || self.meta.try_validate_inline(now, &entry.reads)
                    {
                        return (Rc::clone(&entry.value), false);
                    }
                }
                EvalState::Active => {
                    drop(slot);
                    self.meta.panic_cycle();
                }
                EvalState::Valid(_) | EvalState::Empty => {}
            }
        }
        let mut pending_value = None;
        let mut guard = ActiveGuard::enter(self);
        if !self.meta.dirty.get()
            && let Some(entry) = guard.prev.as_ref()
            && entry.key == key
            && self.meta.validate_reads(now, &entry.reads)
        {
            let Some(entry) = guard.prev.take() else {
                unreachable!("checked Some above");
            };
            let value = Rc::clone(&entry.value);
            drop(guard.finish(EvalState::Valid(entry)));
            return (value, false);
        }
        self.recompute_with_guard(guard, &mut pending_value, key, compute, eq)
    }
}

impl<T: 'static> PullDep for SelectorInner<T> {
    fn validated_rev(&self) -> Option<u64> {
        let now = current_epoch();
        if let Some(valid) = self.check_verified_fast(now) {
            return valid.then(|| self.meta.output_rev.get());
        }
        let mut pending_value = None;
        let guard = ActiveGuard::enter(self);
        let Some(entry) = guard.prev.as_ref() else {
            guard.restore();
            return None;
        };
        if !self.meta.dirty.get() && self.meta.validate_reads(now, &entry.reads) {
            let rev = self.meta.output_rev.get();
            guard.restore();
            return Some(rev);
        }
        match &self.source {
            Source::Computed { compute, eq } => {
                drop(self.recompute_with_guard(guard, &mut pending_value, 0, &mut || compute(), *eq));
                Some(self.meta.output_rev.get())
            }
            Source::AdHoc => {
                // Keep prior cached entry intact so the caller's next `get_eq` can still reuse its
                // `Rc<T>`, while reporting conservatively dirty to downstream observers.
                guard.restore();
                None
            }
        }
    }

    #[inline]
    fn is_verified_at(&self, epoch: (u64, u64)) -> bool {
        self.meta.is_verified_at(epoch)
    }

    fn try_validated_rev_inline(&self, now: (u64, u64), depth: u8) -> InlineRev {
        let Ok(slot) = self.state.try_borrow() else {
            return InlineRev::NeedsPull;
        };
        match &*slot {
            EvalState::Valid(entry) => self.meta.try_validated_rev_inline(
                now,
                depth,
                matches!(self.source, Source::Computed { .. }),
                &entry.reads,
            ),
            EvalState::Empty => InlineRev::Empty,
            EvalState::Active => InlineRev::NeedsPull,
        }
    }
}

pub(super) trait InvalidateTarget {
    fn invalidate_target(&self);
}

impl<T> InvalidateTarget for SelectorInner<T> {
    fn invalidate_target(&self) {
        self.meta.invalidate();
    }
}

#[cfg(test)]
#[path = "reads_reuse_tests.rs"]
mod reads_reuse_tests;
