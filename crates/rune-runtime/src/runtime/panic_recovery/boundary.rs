//! View-only subtree panic boundary ([`panic_boundary`]) and per-boundary latch state.
//!
//! Unlike window-level [`App::recover_panics`](crate::App::recover_panics), a [`panic_boundary`]
//! isolates panics strictly inside `&S -> El` view building (matching React's `<ErrorBoundary>`
//! model) so one broken widget renders its caller-supplied fallback while sibling subtrees and
//! unsaved state stay intact. Imperative `&mut S` event handlers continue to unwind to the window
//! boundary so shared mutable state cannot be left half-updated.

#[cfg(not(panic = "abort"))]
use std::any::Any;
#[cfg(not(panic = "abort"))]
use std::cell::{Cell, RefCell};
use std::hash::Hash;
#[cfg(not(panic = "abort"))]
use std::panic::{AssertUnwindSafe, catch_unwind};
#[cfg(not(panic = "abort"))]
use std::rc::Rc;

use crate::el::El;
use crate::memo::IntoMemoKey;

use super::super::RuntimeCore;
use super::super::commit::Measurement;
#[cfg(not(panic = "abort"))]
use super::{
    LocationScopeGuard, PanicPhase, RecoveryEffect, RecoveryEvent, RecoveryState,
    format_panic_context, panic_message, step, take_captured_location,
};
use super::{PanicRecovery, PanicReport};

#[cfg(not(panic = "abort"))]
mod checkpoint;
#[cfg(not(panic = "abort"))]
mod store;
#[cfg(not(panic = "abort"))]
use checkpoint::MemoCheckpoint;
#[cfg(not(panic = "abort"))]
use store::{BoundaryEntry, BoundaryStore, MAX_TRACKED_BOUNDARIES};

/// Cold per-window storage for deferred `on_panic` notifications and tripped [`panic_boundary`]
/// entries, allocated only after a panic occurs so [`PanicRecovery`] stays within 40 bytes.
#[derive(Default)]
pub(super) struct PanicRecoveryCold {
    pending_notifies: Vec<PanicReport>,
    #[cfg(not(panic = "abort"))]
    boundaries: Option<Box<BoundaryStore>>,
}

impl PanicRecoveryCold {
    #[inline]
    fn is_empty(&self) -> bool {
        #[cfg(not(panic = "abort"))]
        {
            self.pending_notifies.is_empty()
                && self.boundaries.as_deref().is_none_or(|b| b.entries.is_empty())
        }
        #[cfg(panic = "abort")]
        {
            self.pending_notifies.is_empty()
        }
    }
}

#[cfg(not(panic = "abort"))]
struct BoundaryScope {
    store: Option<Box<BoundaryStore>>,
    window_key: Option<Rc<str>>,
    capture_location: bool,
    clock: f64,
    committing: bool,
    full_commit: bool,
    commit_seq: u64,
    /// Lazily allocated generation cell tracked by memos that observe a speculative fallback (or
    /// speculative reset) during a non-committing measurement; bumped when this scope drops so
    /// the speculative result cannot persist into the next committing render.
    speculative_epoch: Option<Rc<Cell<u64>>>,
    pending_notifies: Vec<PanicReport>,
}

#[cfg(not(panic = "abort"))]
impl BoundaryScope {
    #[inline]
    fn speculative_epoch(&mut self) -> Rc<Cell<u64>> {
        Rc::clone(
            self.speculative_epoch
                .get_or_insert_with(|| Rc::new(Cell::new(0))),
        )
    }
}

#[cfg(not(panic = "abort"))]
impl Drop for BoundaryScope {
    #[inline]
    fn drop(&mut self) {
        if let Some(epoch) = &self.speculative_epoch {
            epoch.set(epoch.get().wrapping_add(1));
        }
    }
}

#[cfg(not(panic = "abort"))]
rune_core::tls::thread_local! {
    static BOUNDARY_SCOPES: RefCell<Vec<BoundaryScope>> = const { RefCell::new(Vec::new()) };
}

/// RAII scope guard linking [`panic_boundary`] calls during a view build to the active window's
/// [`PanicRecovery`] store without borrowing it across user closures.
#[cfg(not(panic = "abort"))]
#[must_use]
pub(crate) struct BoundaryScopeGuard(bool);

/// Zero-size no-op scope guard used when `panic = "abort"` bypasses unwind recovery.
#[cfg(panic = "abort")]
#[must_use]
pub(crate) struct BoundaryScopeGuard;

impl BoundaryScopeGuard {
    #[cfg(not(panic = "abort"))]
    #[inline]
    pub(crate) fn finish(mut self, panic: &mut PanicRecovery) {
        self.0 = false;
        let Some(scope) = BOUNDARY_SCOPES
            .try_with(|s| s.borrow_mut().pop())
            .ok()
            .flatten()
        else {
            return;
        };
        panic.restore_boundary_scope(scope);
    }

    #[cfg(panic = "abort")]
    #[inline]
    pub(crate) fn finish(self, _panic: &mut PanicRecovery) {}
}

#[cfg(not(panic = "abort"))]
impl Drop for BoundaryScopeGuard {
    #[inline]
    fn drop(&mut self) {
        if self.0 {
            let popped = BOUNDARY_SCOPES
                .try_with(|s| s.borrow_mut().pop())
                .ok()
                .flatten();
            drop(popped);
        }
    }
}

impl PanicRecovery {
    #[inline]
    fn cold_mut(&mut self) -> &mut PanicRecoveryCold {
        self.cold.get_or_insert_with(Default::default)
    }

    #[inline]
    fn prune_cold(&mut self) {
        if self.cold.as_deref().is_some_and(PanicRecoveryCold::is_empty) {
            self.cold = None;
        }
    }

    pub(super) fn push_pending_notify(&mut self, report: PanicReport) {
        self.cold_mut().pending_notifies.push(report);
    }

    pub(super) fn take_pending_notifies(&mut self) -> Vec<PanicReport> {
        let Some(cold) = self.cold.as_deref_mut() else {
            return Vec::new();
        };
        let notifies = std::mem::take(&mut cold.pending_notifies);
        self.prune_cold();
        notifies
    }

    #[cfg(not(panic = "abort"))]
    pub(super) fn clear_boundaries(&mut self) {
        if let Some(cold) = self.cold.as_deref_mut() {
            cold.boundaries = None;
            self.prune_cold();
        }
    }

    #[cfg(panic = "abort")]
    #[inline]
    pub(super) fn clear_boundaries(&mut self) {}

    /// Sweeps expired `Recovering` entries and unseen `Panicked` entries no longer pinned by any
    /// cached enclosing memo (for example after `MemoCache` drops cold entries on trim or rest).
    #[cfg(not(panic = "abort"))]
    pub(crate) fn trim_boundaries(&mut self, now: Option<f64>) {
        let Some(cold) = self.cold.as_deref_mut() else {
            return;
        };
        if let Some(store) = cold.boundaries.as_deref_mut() {
            if let Some(clock) = now {
                store.last_clock = store.last_clock.max(clock);
            }
            store.prune(store.last_clock, true, true);
            if store.entries.is_empty() {
                cold.boundaries = None;
            }
        }
        self.prune_cold();
    }

    #[cfg(panic = "abort")]
    #[inline]
    pub(crate) fn trim_boundaries(&mut self, _now: Option<f64>) {}

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn tracked_boundary_count(&self) -> usize {
        #[cfg(not(panic = "abort"))]
        {
            self.cold
                .as_deref()
                .and_then(|c| c.boundaries.as_deref())
                .map_or(0, |b| b.entries.len())
        }
        #[cfg(panic = "abort")]
        {
            0
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn has_tracked_boundary(&self, key: &str) -> bool {
        #[cfg(not(panic = "abort"))]
        {
            self.cold
                .as_deref()
                .and_then(|c| c.boundaries.as_deref())
                .is_some_and(|b| b.entries.contains_key(key))
        }
        #[cfg(panic = "abort")]
        {
            let _ = key;
            false
        }
    }

    #[cfg(not(panic = "abort"))]
    #[inline]
    fn take_boundaries(&mut self) -> Option<Box<BoundaryStore>> {
        self.cold.as_deref_mut().and_then(|c| c.boundaries.take())
    }

    #[cfg(not(panic = "abort"))]
    #[inline]
    fn clone_boundaries(&self) -> Option<Box<BoundaryStore>> {
        self.cold
            .as_deref()
            .and_then(|c| c.boundaries.as_deref())
            .map(|b| Box::new(b.clone_isolated()))
    }

    #[cfg(not(panic = "abort"))]
    fn restore_boundary_scope(&mut self, mut scope: BoundaryScope) {
        if !scope.committing {
            return;
        }
        if let Some(mut store) = scope.store.take() {
            if scope.committing {
                store.last_clock = scope.clock;
                if !self.is_panicked() {
                    if scope.full_commit {
                        store.full_commit_seq = scope.commit_seq;
                    }
                    store.prune(scope.clock, scope.full_commit, true);
                }
            }
            if !store.entries.is_empty() {
                self.cold_mut().boundaries = Some(store);
            }
        }
        if !scope.pending_notifies.is_empty() && !self.is_panicked() {
            self.cold_mut()
                .pending_notifies
                .extend(scope.pending_notifies.drain(..));
        }
        self.prune_cold();
    }

    #[cfg(not(panic = "abort"))]
    fn boundary_is_repeat(&self, key: &str) -> bool {
        self.cold
            .as_deref()
            .and_then(|c| c.boundaries.as_deref())
            .and_then(|b| b.entries.get(key))
            .is_some_and(|e| match &e.state {
                RecoveryState::Panicked { report } => report.is_repeat(),
                _ => false,
            })
    }

    #[cfg(not(panic = "abort"))]
    fn recover_boundary(&mut self, key: &str, now: f64) -> bool {
        let Some(cold) = self.cold.as_deref_mut() else {
            return false;
        };
        let Some(store) = cold.boundaries.as_deref_mut() else {
            return false;
        };
        let next_touch = store.touch_counter.saturating_add(1);
        let Some(entry) = store.entries.get_mut(key) else {
            if store.overflow_epoch.is_some() {
                store.bump_overflow_epoch();
                store.last_clock = store.last_clock.max(now);
                return true;
            }
            return false;
        };
        let effects = step(&mut entry.state, RecoveryEvent::Recover { now });
        let rebuild = effects.into_iter().any(|e| e == RecoveryEffect::Rebuild);
        if rebuild {
            entry.bump_epoch();
            entry.touch_seq = next_touch;
            store.touch_counter = next_touch;
            store.last_clock = store.last_clock.max(now);
            store.overflow_notified = false;
            store.bump_overflow_epoch();
        }
        rebuild
    }
}

impl Measurement<'_> {
    #[cfg(not(panic = "abort"))]
    #[inline]
    pub(crate) fn enter_boundaries(&mut self, full: bool) -> BoundaryScopeGuard {
        let store = if self.committing {
            self.panic.take_boundaries()
        } else {
            self.panic.clone_boundaries()
        };
        let full_commit = full && self.committing && !self.panic.is_panicked();
        let commit_seq = match store.as_deref() {
            Some(s) if full_commit => s.full_commit_seq.saturating_add(1),
            Some(s) => s.full_commit_seq,
            None => u64::from(full_commit),
        };
        let scope = BoundaryScope {
            store,
            window_key: self.window_key.clone(),
            capture_location: self.panic.capture_location(),
            clock: self.clock,
            committing: self.committing,
            full_commit,
            commit_seq,
            speculative_epoch: None,
            pending_notifies: Vec::new(),
        };
        BOUNDARY_SCOPES.with_borrow_mut(|s| s.push(scope));
        BoundaryScopeGuard(true)
    }

    #[cfg(panic = "abort")]
    #[inline]
    pub(crate) fn enter_boundaries(&mut self, _full: bool) -> BoundaryScopeGuard {
        BoundaryScopeGuard
    }
}

impl RuntimeCore {
    /// Clears a latched [`panic_boundary`] keyed `key` on this window so the next commit retries
    /// building its subtree.
    #[cfg(not(panic = "abort"))]
    pub(crate) fn recover_panic_boundary(&mut self, key: &str) {
        if key.is_empty() {
            return;
        }
        if self.commit.panic.in_hook() && self.commit.panic.boundary_is_repeat(key) {
            return;
        }
        let now = self.now_clock();
        if self.commit.panic.recover_boundary(key, now) {
            self.commit.set_state_unchanged(false);
            self.commit.request_reveal_settle();
            self.commit.dirty = true;
            self.frame.set_poll_capped(false);
        }
    }

    #[cfg(panic = "abort")]
    #[inline]
    pub(crate) fn recover_panic_boundary(&mut self, _key: &str) {}
}

#[cfg(not(panic = "abort"))]
enum EntryAction {
    Latched {
        report: PanicReport,
        epoch: Option<Rc<Cell<u64>>>,
    },
    Run {
        capture_location: bool,
        in_scope: bool,
        was_recovering: bool,
        speculative_epoch: Option<Rc<Cell<u64>>>,
    },
}

#[cfg(not(panic = "abort"))]
#[inline]
fn run_action(capture_location: bool, in_scope: bool, was_recovering: bool) -> EntryAction {
    EntryAction::Run {
        capture_location,
        in_scope,
        was_recovering,
        speculative_epoch: None,
    }
}

#[cfg(not(panic = "abort"))]
fn before_build(
    key: &str,
    hash_reset: &dyn Fn() -> u64,
    verifying: bool,
) -> (EntryAction, Option<u64>) {
    enum Lookup {
        Done(EntryAction),
        NeedHash,
    }
    let lookup = BOUNDARY_SCOPES.with_borrow(|scopes| {
        let Some(scope) = scopes.last() else {
            return Lookup::Done(run_action(false, false, false));
        };
        let has_entry = scope
            .store
            .as_deref()
            .is_some_and(|store| store.entries.contains_key(key));
        if has_entry {
            Lookup::NeedHash
        } else {
            Lookup::Done(run_action(scope.capture_location, true, false))
        }
    });
    if let Lookup::Done(action) = lookup {
        return (action, None);
    }
    // Hash `reset_key` outside any `BOUNDARY_SCOPES` borrow so a user `Hash` impl that re-enters
    // `panic_boundary` cannot trigger a `RefCell` borrow panic.
    let reset_hash = hash_reset();
    BOUNDARY_SCOPES.with_borrow_mut(|scopes| {
        let Some(scope) = scopes.last_mut() else {
            return (run_action(false, false, false), Some(reset_hash));
        };
        let capture_location = scope.capture_location;
        let committing = scope.committing;
        let commit_seq = scope.commit_seq;
        let Some(store) = scope.store.as_deref_mut() else {
            return (run_action(capture_location, true, false), Some(reset_hash));
        };
        let Some((reset_changed, is_active)) = store
            .entries
            .get(key)
            .map(|e| (e.reset_hash != reset_hash, e.state != RecoveryState::Healthy))
        else {
            return (run_action(capture_location, true, false), Some(reset_hash));
        };
        if reset_changed {
            if committing && !verifying {
                if let Some(removed) = store.entries.remove(key) {
                    removed.bump_epoch();
                    store.overflow_notified = false;
                    store.bump_overflow_epoch();
                }
                if store.entries.is_empty() {
                    scope.store = None;
                }
                return (run_action(capture_location, true, false), Some(reset_hash));
            }
            let speculative_epoch =
                (!committing && !verifying && is_active).then(|| scope.speculative_epoch());
            return (
                EntryAction::Run {
                    capture_location,
                    in_scope: true,
                    was_recovering: false,
                    speculative_epoch,
                },
                Some(reset_hash),
            );
        }
        let next_touch = (committing && !verifying).then(|| store.next_touch());
        let entry = store
            .entries
            .get_mut(key)
            .expect("boundary entry present after lookup");
        if let Some(touch) = next_touch {
            entry.last_seen_commit = commit_seq;
            entry.touch_seq = touch;
        }
        let action = match &entry.state {
            RecoveryState::Panicked { report } => EntryAction::Latched {
                report: (**report).clone(),
                epoch: (!verifying).then(|| Rc::clone(&entry.epoch)),
            },
            RecoveryState::Recovering { .. } => run_action(capture_location, true, true),
            RecoveryState::Healthy => run_action(capture_location, true, false),
        };
        (action, Some(reset_hash))
    })
}

#[cfg(not(panic = "abort"))]
#[cold]
#[inline(never)]
fn note_boundary_healthy(key: &str) {
    BOUNDARY_SCOPES.with_borrow_mut(|scopes| {
        let Some(scope) = scopes.last_mut() else {
            return;
        };
        if !scope.committing {
            return;
        }
        let now = scope.clock;
        let Some(store) = scope.store.as_deref_mut() else {
            return;
        };
        let remove = if let Some(entry) = store.entries.get_mut(key) {
            let _ = step(&mut entry.state, RecoveryEvent::HealthyBuild { now });
            entry.state == RecoveryState::Healthy
        } else {
            false
        };
        if remove {
            store.entries.remove(key);
            store.overflow_notified = false;
            store.bump_overflow_epoch();
            if store.entries.is_empty() {
                scope.store = None;
            }
        }
    });
}

#[cfg(not(panic = "abort"))]
#[cold]
#[inline(never)]
fn record_boundary_panic(
    key: &str,
    reset_hash: u64,
    payload: Box<dyn Any + Send>,
    location: Option<String>,
    persist: bool,
) -> (PanicReport, Option<Rc<Cell<u64>>>) {
    let message = panic_message(&*payload);
    drop(payload);
    BOUNDARY_SCOPES.with_borrow_mut(|scopes| {
        let Some(scope) = scopes.last_mut() else {
            let context = format_panic_context(None, Some(key));
            let report = PanicReport::with_meta(
                PanicPhase::View,
                message,
                1,
                false,
                0.0,
                location,
                context,
            );
            return (report, None);
        };
        let context = format_panic_context(scope.window_key.as_deref(), Some(key));
        let now = scope.clock;
        if !persist || !scope.committing {
            let report = PanicReport::with_meta(
                PanicPhase::View,
                message,
                1,
                false,
                now,
                location,
                context,
            );
            // Track this scope's transient epoch on any enclosing `memo` / `region` built during a
            // non-committing measurement; `BoundaryScope::drop` bumps it once the probe ends so
            // the speculative fallback cannot stay cached into the next committing render.
            let epoch = (persist && !scope.committing).then(|| scope.speculative_epoch());
            return (report, epoch);
        }
        let commit_seq = scope.commit_seq;
        let store = scope
            .store
            .get_or_insert_with(|| Box::new(BoundaryStore::new(commit_seq, now)));
        let is_new = !store.entries.contains_key(key);
        if is_new {
            store.evict_to(MAX_TRACKED_BOUNDARIES.saturating_sub(1), now, commit_seq);
            if store.entries.len() >= MAX_TRACKED_BOUNDARIES {
                let report = PanicReport::with_meta(
                    PanicPhase::View,
                    message,
                    1,
                    false,
                    now,
                    location,
                    context,
                );
                if !store.overflow_notified {
                    store.overflow_notified = true;
                    scope.pending_notifies.push(report.clone());
                }
                return (report, Some(store.overflow_epoch()));
            }
            let touch = store.next_touch();
            store
                .entries
                .insert(Rc::from(key), BoundaryEntry::new(reset_hash, commit_seq, touch));
        } else {
            let touch = store.next_touch();
            let entry = store.entries.get_mut(key).expect("existing boundary entry");
            entry.last_seen_commit = commit_seq;
            entry.touch_seq = touch;
        }
        let entry = store.entries.get_mut(key).expect("inserted boundary entry");
        entry.reset_hash = reset_hash;
        let effects = step(
            &mut entry.state,
            RecoveryEvent::Panicked {
                phase: PanicPhase::View,
                message,
                location,
                context,
                now,
            },
        );
        let report = match &entry.state {
            RecoveryState::Panicked { report } => (**report).clone(),
            _ => unreachable!("step(Panicked) always enters Panicked"),
        };
        let epoch = Rc::clone(&entry.epoch);
        if effects.into_iter().any(|e| e == RecoveryEffect::NotifyApp) {
            scope.pending_notifies.push(report.clone());
        }
        (report, Some(epoch))
    })
}

#[inline]
#[cfg_attr(debug_assertions, track_caller)]
fn attach_key_if_absent(mut el: El, key: &str) -> El {
    if el.key.as_deref().is_none() && !key.is_empty() {
        el.key.set_from_memo_key(key);
    }
    el
}

#[cfg(not(panic = "abort"))]
#[cfg_attr(debug_assertions, track_caller)]
fn panic_boundary_inner(
    key: &str,
    hash_reset: &dyn Fn() -> u64,
    build: &mut dyn FnMut() -> El,
    fallback: &mut dyn FnMut(&PanicReport) -> El,
) -> El {
    let checkpoint = MemoCheckpoint::capture();
    let verifying = checkpoint.is_verifying();
    let (action, reset_hash) = before_build(key, hash_reset, verifying);
    let (capture_location, in_scope, was_recovering, speculative_epoch) = match action {
        EntryAction::Latched { report, epoch } => {
            if let Some(epoch) = epoch {
                crate::memo::track_generation(&epoch);
            }
            return attach_key_if_absent(fallback(&report), key);
        }
        EntryAction::Run {
            capture_location,
            in_scope,
            was_recovering,
            speculative_epoch,
        } => (capture_location, in_scope, was_recovering, speculative_epoch),
    };
    if let Some(epoch) = &speculative_epoch {
        crate::memo::track_generation(epoch);
    }
    let loc_guard = LocationScopeGuard::enter(capture_location);
    match catch_unwind(AssertUnwindSafe(build)) {
        Ok(el) => {
            drop(loc_guard);
            if was_recovering && !verifying {
                note_boundary_healthy(key);
            }
            attach_key_if_absent(el, key)
        }
        Err(payload) => {
            let location = take_captured_location(capture_location);
            drop(loc_guard);
            checkpoint.rewind();
            let (report, epoch) = record_boundary_panic(
                key,
                reset_hash.unwrap_or_else(hash_reset),
                payload,
                location,
                in_scope && !verifying,
            );
            if let Some(epoch) = epoch.or(speculative_epoch) {
                crate::memo::track_generation(&epoch);
            }
            attach_key_if_absent(fallback(&report), key)
        }
    }
}

/// Runs `build` inside a view-only panic boundary keyed `key`, rendering `fallback(&report)` in
/// its place when `build` unwinds instead of replacing the entire window.
///
/// The caught [`PanicReport`] carries [`PanicPhase::View`], [`PanicReport::context`] naming
/// `key` (and the window key when explicitly named), and [`PanicReport::location`] when the
/// window opts into [`App::capture_panic_location`](crate::App::capture_panic_location). Any
/// active thread-local memo/region/retained-region stack frames pushed inside `build` are
/// unwound before `fallback` runs so sibling subtrees continue rendering cleanly.
///
/// Once tripped, the boundary stays latched on this window (skipping `build` and rendering
/// `fallback` directly) until `reset_key` changes or
/// [`Tx::recover_panic_at`](crate::Tx::recover_panic_at) /
/// [`Runtime::recover_panic_at`](crate::Runtime::recover_panic_at) clears `key` (and notifies
/// [`App::on_panic`](crate::App::on_panic) when registered). If `fallback` itself panics, the
/// unwind propagates to any enclosing boundary or window-level
/// [`App::recover_panics`](crate::App::recover_panics).
///
/// Only view-building (`&S -> El`) panics are caught; panics inside `&mut S` event handlers
/// continue to unwind to the window boundary so shared mutable state is never left half-updated.
/// On `panic = "abort"` targets (such as default `wasm32`), `catch_unwind` cannot intercept aborts
/// and this function runs `build` directly.
#[inline]
#[cfg_attr(debug_assertions, track_caller)]
pub fn panic_boundary(
    key: impl IntoMemoKey,
    reset_key: impl Hash,
    build: impl FnOnce() -> El,
    fallback: impl FnOnce(&PanicReport) -> El,
) -> El {
    #[cfg(panic = "abort")]
    {
        let _ = (reset_key, fallback);
        attach_key_if_absent(build(), key.memo_key_str())
    }
    #[cfg(not(panic = "abort"))]
    {
        let mut build = Some(build);
        let mut fallback = Some(fallback);
        panic_boundary_inner(
            key.memo_key_str(),
            &|| crate::memo::hash_of(&reset_key),
            &mut || build.take().expect("panic_boundary builds once")(),
            &mut |report| fallback.take().expect("panic_boundary fallback builds once")(report),
        )
    }
}
