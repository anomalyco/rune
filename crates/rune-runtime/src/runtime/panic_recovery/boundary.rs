//! View-only subtree panic boundary ([`panic_boundary`]) and per-boundary latch state.
//!
//! Unlike window-level [`App::recover_panics`](crate::App::recover_panics), a [`panic_boundary`]
//! isolates panics strictly inside `&S -> El` view building (matching React's `<ErrorBoundary>`
//! model) so one broken widget renders its caller-supplied fallback while sibling subtrees and
//! unsaved state stay intact. Imperative `&mut S` event handlers continue to unwind to the window
//! boundary so shared mutable state cannot be left half-updated.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::hash::Hash;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use rune_core::FxHashMap;

use crate::el::El;
use crate::memo::IntoMemoKey;
use crate::memo::provided::IdNode;

use super::super::RuntimeCore;
use super::super::commit::Measurement;
use super::{
    LocationScopeGuard, PanicPhase, PanicRecovery, PanicReport, RecoveryEffect, RecoveryEvent,
    RecoveryState, format_panic_context, panic_message, step, take_captured_location,
};

struct BoundaryEntry {
    reset_hash: u64,
    state: RecoveryState,
    /// Bumped whenever this boundary transitions out of a latched state so any enclosing `memo`
    /// or `region` that cached its fallback invalidates without evicting sibling memos.
    epoch: Rc<Cell<u64>>,
}

impl BoundaryEntry {
    fn new(reset_hash: u64) -> Self {
        Self {
            reset_hash,
            state: RecoveryState::Healthy,
            epoch: Rc::new(Cell::new(0)),
        }
    }

    #[inline]
    fn bump_epoch(&self) {
        self.epoch.set(self.epoch.get().wrapping_add(1));
    }
}

#[derive(Default)]
struct BoundaryStore {
    entries: FxHashMap<Rc<str>, BoundaryEntry>,
}

/// Cold per-window storage for deferred `on_panic` notifications and tripped [`panic_boundary`]
/// entries, allocated only after a panic occurs so [`PanicRecovery`] stays within 40 bytes.
#[derive(Default)]
pub(super) struct PanicRecoveryCold {
    pending_notifies: Vec<PanicReport>,
    boundaries: Option<Box<BoundaryStore>>,
}

impl PanicRecoveryCold {
    #[inline]
    fn is_empty(&self) -> bool {
        self.pending_notifies.is_empty()
            && self.boundaries.as_deref().is_none_or(|b| b.entries.is_empty())
    }
}

struct BoundaryScope {
    store: Option<Box<BoundaryStore>>,
    window_key: Option<Rc<str>>,
    capture_location: bool,
    clock: f64,
    committing: bool,
    pending_notifies: Vec<PanicReport>,
}

thread_local! {
    static BOUNDARY_SCOPES: RefCell<Vec<BoundaryScope>> = const { RefCell::new(Vec::new()) };
}

/// RAII scope guard linking [`panic_boundary`] calls during a view build to the active window's
/// [`PanicRecovery`] store without borrowing it across user closures.
#[must_use]
pub(crate) struct BoundaryScopeGuard(bool);

impl BoundaryScopeGuard {
    #[inline]
    pub(crate) fn finish(mut self, panic: &mut PanicRecovery) {
        self.0 = false;
        let Some(scope) = BOUNDARY_SCOPES.try_with(|s| s.borrow_mut().pop()).ok().flatten() else {
            return;
        };
        panic.restore_boundary_scope(scope);
    }
}

impl Drop for BoundaryScopeGuard {
    #[inline]
    fn drop(&mut self) {
        if self.0 {
            BOUNDARY_SCOPES
                .try_with(|s| {
                    s.borrow_mut().pop();
                })
                .ok();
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

    pub(super) fn clear_boundaries(&mut self) {
        if let Some(cold) = self.cold.as_deref_mut() {
            cold.boundaries = None;
            self.prune_cold();
        }
    }

    #[inline]
    fn take_boundaries(&mut self) -> Option<Box<BoundaryStore>> {
        self.cold.as_deref_mut().and_then(|c| c.boundaries.take())
    }

    fn restore_boundary_scope(&mut self, scope: BoundaryScope) {
        if let Some(store) = scope.store
            && !store.entries.is_empty()
        {
            self.cold_mut().boundaries = Some(store);
        }
        if !scope.pending_notifies.is_empty() && !self.is_panicked() {
            self.cold_mut().pending_notifies.extend(scope.pending_notifies);
        }
        self.prune_cold();
    }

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

    fn recover_boundary(&mut self, key: &str, now: f64) -> bool {
        let Some(cold) = self.cold.as_deref_mut() else {
            return false;
        };
        let Some(store) = cold.boundaries.as_deref_mut() else {
            return false;
        };
        let Some(entry) = store.entries.get_mut(key) else {
            return false;
        };
        let effects = step(&mut entry.state, RecoveryEvent::Recover { now });
        let rebuild = effects.into_iter().any(|e| e == RecoveryEffect::Rebuild);
        if rebuild {
            entry.bump_epoch();
        }
        rebuild
    }
}

impl Measurement<'_> {
    #[inline]
    pub(crate) fn enter_boundaries(&mut self) -> BoundaryScopeGuard {
        let scope = BoundaryScope {
            store: self.panic.take_boundaries(),
            window_key: self.window_key.clone(),
            capture_location: self.panic.capture_location(),
            clock: self.clock,
            committing: self.committing,
            pending_notifies: Vec::new(),
        };
        BOUNDARY_SCOPES.with_borrow_mut(|s| s.push(scope));
        BoundaryScopeGuard(true)
    }
}

impl RuntimeCore {
    /// Clears a latched [`panic_boundary`] keyed `key` on this window so the next commit retries
    /// building its subtree.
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
}

struct InnerMemoCheckpoint {
    path_len: usize,
    nested_len: usize,
    reads_len: usize,
    parent_nested_len: usize,
    retained_region: u64,
    verifying: bool,
    env: u64,
    provided: Option<Rc<IdNode>>,
}

struct MemoCheckpoint {
    scopes_len: usize,
    inner: Option<InnerMemoCheckpoint>,
}

impl MemoCheckpoint {
    #[inline]
    fn capture() -> Self {
        crate::memo::SCOPES.with_borrow(|scopes| {
            let inner = scopes.last().map(|s| InnerMemoCheckpoint {
                path_len: s.path.len(),
                nested_len: s.nested.len(),
                reads_len: s.reads.len(),
                parent_nested_len: s.nested.last().map_or(0, Vec::len),
                retained_region: s.retained_region,
                verifying: s.verifying,
                env: s.env,
                provided: s.provided.clone(),
            });
            Self {
                scopes_len: scopes.len(),
                inner,
            }
        })
    }

    #[inline]
    fn is_verifying(&self) -> bool {
        self.inner.as_ref().is_some_and(|i| i.verifying)
    }

    #[cold]
    #[inline(never)]
    fn rewind(self) {
        crate::memo::SCOPES
            .try_with(|scopes| {
                let Ok(mut scopes) = scopes.try_borrow_mut() else {
                    return;
                };
                scopes.truncate(self.scopes_len);
                let (Some(inner), Some(s)) = (self.inner, scopes.last_mut()) else {
                    return;
                };
                s.path.truncate(inner.path_len);
                s.nested.truncate(inner.nested_len);
                if let Some(parent) = s.nested.last_mut() {
                    parent.truncate(inner.parent_nested_len);
                }
                while s.reads.len() > inner.reads_len {
                    if let Some(reads) = s.reads.pop() {
                        crate::memo::reads::recycle_reads(reads);
                    }
                }
                s.retained_region = inner.retained_region;
                s.verifying = inner.verifying;
                s.env = inner.env;
                s.provided = inner.provided;
            })
            .ok();
    }
}

enum EntryAction {
    Latched {
        report: PanicReport,
        epoch: Option<Rc<Cell<u64>>>,
    },
    Run {
        capture_location: bool,
        in_scope: bool,
        was_recovering: bool,
    },
}

fn before_build(
    key: &str,
    hash_reset: &dyn Fn() -> u64,
    verifying: bool,
) -> (EntryAction, Option<u64>) {
    BOUNDARY_SCOPES.with_borrow_mut(|scopes| {
        let Some(scope) = scopes.last_mut() else {
            return (
                EntryAction::Run {
                    capture_location: false,
                    in_scope: false,
                    was_recovering: false,
                },
                None,
            );
        };
        let capture_location = scope.capture_location;
        let committing = scope.committing;
        let Some(store) = scope.store.as_deref_mut() else {
            return (
                EntryAction::Run {
                    capture_location,
                    in_scope: true,
                    was_recovering: false,
                },
                None,
            );
        };
        let Some(entry) = store.entries.get(key) else {
            return (
                EntryAction::Run {
                    capture_location,
                    in_scope: true,
                    was_recovering: false,
                },
                None,
            );
        };
        let reset_hash = hash_reset();
        if entry.reset_hash != reset_hash {
            if committing && !verifying {
                if let Some(removed) = store.entries.remove(key) {
                    removed.bump_epoch();
                }
                if store.entries.is_empty() {
                    scope.store = None;
                }
            }
            return (
                EntryAction::Run {
                    capture_location,
                    in_scope: true,
                    was_recovering: false,
                },
                Some(reset_hash),
            );
        }
        match &entry.state {
            RecoveryState::Panicked { report } => (
                EntryAction::Latched {
                    report: (**report).clone(),
                    epoch: (!verifying).then(|| Rc::clone(&entry.epoch)),
                },
                Some(reset_hash),
            ),
            RecoveryState::Recovering { .. } => (
                EntryAction::Run {
                    capture_location,
                    in_scope: true,
                    was_recovering: true,
                },
                Some(reset_hash),
            ),
            RecoveryState::Healthy => (
                EntryAction::Run {
                    capture_location,
                    in_scope: true,
                    was_recovering: false,
                },
                Some(reset_hash),
            ),
        }
    })
}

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
            if store.entries.is_empty() {
                scope.store = None;
            }
        }
    });
}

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
            return (report, None);
        }
        let store = scope.store.get_or_insert_with(Default::default);
        if !store.entries.contains_key(key) {
            store.entries.insert(Rc::from(key), BoundaryEntry::new(reset_hash));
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
    let (capture_location, in_scope, was_recovering) = match action {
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
        } => (capture_location, in_scope, was_recovering),
    };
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
            if let Some(epoch) = epoch {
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
    let mut build = Some(build);
    let mut fallback = Some(fallback);
    panic_boundary_inner(
        key.memo_key_str(),
        &|| crate::memo::hash_of(&reset_key),
        &mut || build.take().expect("panic_boundary builds once")(),
        &mut |report| fallback.take().expect("panic_boundary fallback builds once")(report),
    )
}
