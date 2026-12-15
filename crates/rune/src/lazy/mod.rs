//! Reusable on-demand loading state machine (`LazySlot`, `LazyState`, `LazyOptions`), `Tx` timer
//! drivers, and ergonomic view helpers (`lazy_el`, `lazy_state_el`, `LazyView`).
//!
//! All core loading state-machine types live in [`rune_core::lazy`] with zero extra dependencies
//! and no system-clock reads; this module re-exports them and adds [`Tx`] wake-key wiring and
//! [`El`] placeholder/loading/error/ready rendering helpers.
//!
//! ```no_run
//! use rune::{Cx, El, Tx, WakeKey, col, el, text};
//! use rune::lazy::{LazySlot, LazyView, drive_slot, retry_slot};
//!
//! const PACK_WAKE: WakeKey = WakeKey::new(1);
//!
//! pub struct App {
//!     pub pack: LazySlot<String, String>,
//! }
//!
//! pub fn poll(s: &mut App, _now: f64, tx: &mut Tx) -> bool {
//!     drive_slot(&mut s.pack, PACK_WAKE, tx, |_attempt, _completer| {
//!         // Spawn background work and settle via `completer.complete(...)`.
//!     })
//! }
//!
//! pub fn view(s: &App, _: &mut Cx<App>) -> El {
//!     LazyView::new(&s.pack)
//!         .placeholder(|| text("Loading feature…"))
//!         .failed(|err| {
//!             col()
//!                 .child(text(format!("Failed: {err}")))
//!                 .child(el().key("retry").on_press(|s: &mut App, tx: &mut Tx| {
//!                     retry_slot(&mut s.pack, PACK_WAKE, tx, |_attempt, _completer| {});
//!                 }))
//!         })
//!         .ready(|pack| text(pack.as_str()))
//!         .finish()
//! }
//! ```

#![forbid(unsafe_code)]

use crate::el::{El, Tx, WakeKey};

pub use rune_core::lazy::{
    Attempt, DEFAULT_DEADLINE, DEFAULT_INITIAL_BACKOFF, DEFAULT_MAX_BACKOFF, LazyCompleter,
    LazyEffect, LazyError, LazyOptions, LazySlot, LazyState, LazyStep,
};

/// Applies a [`LazyStep`]'s timer effects to `tx` under `key`, returning the fenced [`Attempt`]
/// started by this step (if any).
///
/// Uses [`Tx::wake_at_key`] and [`Tx::cancel_wake`] so repeated polls coalesce in place and
/// settling into `Ready` or `Failed` disarms the timer immediately.
pub fn apply_step(step: &LazyStep, key: WakeKey, tx: &mut Tx) -> Option<Attempt> {
    let mut started = None;
    step.for_each_effect(|effect| match effect {
        LazyEffect::StartLoad(attempt) => started = Some(attempt),
        LazyEffect::WakeAt(due) => tx.wake_at_key(key, due),
        LazyEffect::CancelWake => tx.cancel_wake(key),
    });
    started
}

fn apply_step_with<T, E>(
    slot: &LazySlot<T, E>,
    step: &LazyStep,
    key: WakeKey,
    tx: &mut Tx,
    start: impl FnOnce(Attempt, LazyCompleter<T, E>),
) {
    if let Some(attempt) = apply_step(step, key, tx) {
        start(attempt, slot.completer(attempt));
    }
}

/// Advances `slot` at `tx.clock()`, applies its timer effects to `tx` under `key`, and invokes
/// `start(attempt, completer)` if an automatic retry launched a new attempt.
///
/// Returns `true` iff the slot's visible [`LazyState`] changed — suitable as the direct return
/// value of `AppSpec::poll` so idle or pending windows skip view rebuilds.
pub fn drive_slot<T, E>(
    slot: &mut LazySlot<T, E>,
    key: WakeKey,
    tx: &mut Tx,
    start: impl FnOnce(Attempt, LazyCompleter<T, E>),
) -> bool {
    let step = slot.poll(tx.clock());
    apply_step_with(slot, &step, key, tx, start);
    step.changed
}

/// Starts `slot` if [`LazyState::Idle`], applying its timer effects to `tx` under `key` and
/// invoking `start(attempt, completer)` when a new attempt starts.
///
/// Returns `true` iff the slot's visible [`LazyState`] changed.
pub fn start_slot<T, E>(
    slot: &mut LazySlot<T, E>,
    key: WakeKey,
    tx: &mut Tx,
    start: impl FnOnce(Attempt, LazyCompleter<T, E>),
) -> bool {
    let step = slot.load(tx.clock());
    apply_step_with(slot, &step, key, tx, start);
    step.changed
}

/// Retries `slot` at `tx.clock()` (from `Failed`, `Idle`, or while `Loading`), applying its timer
/// effects to `tx` under `key` and invoking `start(attempt, completer)` when a new attempt starts.
///
/// Returns `true` iff the slot's visible [`LazyState`] changed.
pub fn retry_slot<T, E>(
    slot: &mut LazySlot<T, E>,
    key: WakeKey,
    tx: &mut Tx,
    start: impl FnOnce(Attempt, LazyCompleter<T, E>),
) -> bool {
    let step = slot.retry(tx.clock());
    apply_step_with(slot, &step, key, tx, start);
    step.changed
}

/// Unconditionally starts a fresh load for `slot` at `tx.clock()` from any state, superseding any
/// in-flight attempt, applying its timer effects to `tx` under `key`, and invoking
/// `start(attempt, completer)`.
///
/// Returns `true` iff the slot's visible [`LazyState`] changed.
pub fn reload_slot<T, E>(
    slot: &mut LazySlot<T, E>,
    key: WakeKey,
    tx: &mut Tx,
    start: impl FnOnce(Attempt, LazyCompleter<T, E>),
) -> bool {
    let step = slot.reload(tx.clock());
    apply_step_with(slot, &step, key, tx, start);
    step.changed
}

/// Resets `slot` back to [`LazyState::Idle`], cancelling any armed wake under `key`.
///
/// Returns `true` iff the slot's visible [`LazyState`] changed.
pub fn reset_slot<T, E>(slot: &mut LazySlot<T, E>, key: WakeKey, tx: &mut Tx) -> bool {
    let step = slot.reset();
    apply_step(&step, key, tx);
    step.changed
}

/// Renders a [`LazySlot`] by selecting between a shared `placeholder` (for `Idle` and `Loading`),
/// `failed` (receiving `&LazyError<E>`), and `ready` (receiving `&T`).
///
/// Only the matching closure is called, so inactive branches build zero elements.
pub fn lazy_el<T, E>(
    slot: &LazySlot<T, E>,
    placeholder: impl FnOnce() -> El,
    failed: impl FnOnce(&LazyError<E>) -> El,
    ready: impl FnOnce(&T) -> El,
) -> El {
    match slot.state() {
        LazyState::Idle | LazyState::Loading => placeholder(),
        LazyState::Failed(err) => failed(err),
        LazyState::Ready(value) => ready(value),
    }
}

/// Renders any [`LazyState`] with dedicated builders for `Idle`, `Loading`, `Failed`, and `Ready`.
///
/// Only the matching closure is called, so inactive branches build zero elements.
pub fn lazy_state_el<T, E>(
    state: &LazyState<T, E>,
    idle: impl FnOnce() -> El,
    loading: impl FnOnce() -> El,
    failed: impl FnOnce(&E) -> El,
    ready: impl FnOnce(&T) -> El,
) -> El {
    match state {
        LazyState::Idle => idle(),
        LazyState::Loading => loading(),
        LazyState::Failed(err) => failed(err),
        LazyState::Ready(value) => ready(value),
    }
}

/// Fluent, zero-allocation view builder for a [`LazySlot`] that evaluates only the closure
/// matching the slot's current [`LazyState`].
///
/// Call [`Self::region`] to wrap every branch in a stable keyed accessible landmark that toggles
/// [`El::busy`] (`aria-busy`) while loading, and [`Self::announce_failed`] /
/// [`Self::announce_ready`] to emit one-shot live-region announcements when an attempt settles
/// without stealing keyboard focus.
pub struct LazyView<'a, T, E> {
    slot: &'a LazySlot<T, E>,
    built: Option<El>,
    matched_idle_branch: bool,
    region: Option<(String, String, &'static str)>,
    announce: Option<(u64, String, crate::LiveRegion)>,
}

impl<'a, T, E> LazyView<'a, T, E> {
    /// Starts a fluent view over `slot`'s current [`LazyState`].
    pub const fn new(slot: &'a LazySlot<T, E>) -> Self {
        Self {
            slot,
            built: None,
            matched_idle_branch: false,
            region: None,
            announce: None,
        }
    }

    /// Wraps the rendered branch in a stable accessible landmark container with `key`, `label`,
    /// and role `"region"` (override with [`Self::region_role`]).
    ///
    /// Automatically marks the container [`El::busy`] (`aria-busy`) while the slot is loading or
    /// displaying a [`Self::placeholder`] in [`LazyState::Idle`], and clears `busy` once settled
    /// (`Ready` or `Failed`) or when rendering an explicit [`Self::idle`] branch.
    pub fn region(mut self, key: impl Into<String>, label: impl Into<String>) -> Self {
        let role = self.region.as_ref().map_or("region", |r| r.2);
        self.region = Some((key.into(), label.into(), role));
        self
    }

    /// Overrides the accessible role on the wrapper configured by [`Self::region`] (default
    /// `"region"`, for example `"tabpanel"`). No-op if [`Self::region`] has not been called.
    pub fn region_role(mut self, role: &'static str) -> Self {
        if let Some((_, _, r)) = &mut self.region {
            *r = role;
        }
        self
    }

    /// Queues a one-shot [`crate::LiveRegion::Polite`] announcement when the slot settles into
    /// [`LazyState::Failed`] on a non-initial commit.
    ///
    /// Deduplicated per `(region, settled_attempt)` across extra commits and unmount/remount
    /// cycles, and suppressed on the initial frame when the slot starts pre-settled. Only runs
    /// `f` while the slot is failed with a settled attempt.
    pub fn announce_failed<S: Into<String>>(
        self,
        f: impl FnOnce(&'a LazyError<E>) -> S,
    ) -> Self {
        self.announce_failed_with(crate::LiveRegion::Polite, f)
    }

    /// Like [`Self::announce_failed`], with an explicit [`crate::LiveRegion`] politeness level.
    pub fn announce_failed_with<S: Into<String>>(
        mut self,
        how: crate::LiveRegion,
        f: impl FnOnce(&'a LazyError<E>) -> S,
    ) -> Self {
        if how != crate::LiveRegion::Off
            && let LazyState::Failed(err) = self.slot.state()
            && let Some(attempt) = self.slot.settled_attempt()
        {
            let text = f(err).into();
            if !text.trim().is_empty() {
                self.announce = Some((attempt.0, text, how));
            }
        }
        self
    }

    /// Queues a one-shot [`crate::LiveRegion::Polite`] announcement when the slot settles into
    /// [`LazyState::Ready`] on a non-initial commit.
    ///
    /// Deduplicated per `(region, settled_attempt)` across extra commits and unmount/remount
    /// cycles, and suppressed on the initial frame when the slot starts pre-settled. Only runs
    /// `f` while the slot is ready with a settled attempt.
    pub fn announce_ready<S: Into<String>>(self, f: impl FnOnce(&'a T) -> S) -> Self {
        self.announce_ready_with(crate::LiveRegion::Polite, f)
    }

    /// Like [`Self::announce_ready`], with an explicit [`crate::LiveRegion`] politeness level.
    pub fn announce_ready_with<S: Into<String>>(
        mut self,
        how: crate::LiveRegion,
        f: impl FnOnce(&'a T) -> S,
    ) -> Self {
        if how != crate::LiveRegion::Off
            && let LazyState::Ready(value) = self.slot.state()
            && let Some(attempt) = self.slot.settled_attempt()
        {
            let text = f(value).into();
            if !text.trim().is_empty() {
                self.announce = Some((attempt.0, text, how));
            }
        }
        self
    }

    /// Renders when the slot is [`LazyState::Idle`].
    pub fn idle(mut self, f: impl FnOnce() -> El) -> Self {
        if self.built.is_none() && self.slot.is_idle() {
            self.built = Some(f());
            self.matched_idle_branch = true;
        }
        self
    }

    /// Renders when the slot is [`LazyState::Loading`].
    pub fn loading(mut self, f: impl FnOnce() -> El) -> Self {
        if self.built.is_none() && self.slot.is_loading() {
            self.built = Some(f());
        }
        self
    }

    /// Renders when the slot is [`LazyState::Idle`] or [`LazyState::Loading`] (if neither
    /// [`Self::idle`] nor [`Self::loading`] already matched).
    pub fn placeholder(mut self, f: impl FnOnce() -> El) -> Self {
        if self.built.is_none()
            && matches!(self.slot.state(), LazyState::Idle | LazyState::Loading)
        {
            self.built = Some(f());
        }
        self
    }

    /// Renders when the slot is [`LazyState::Failed`].
    pub fn failed(mut self, f: impl FnOnce(&'a LazyError<E>) -> El) -> Self {
        if self.built.is_none()
            && let LazyState::Failed(err) = self.slot.state()
        {
            self.built = Some(f(err));
        }
        self
    }

    /// Renders when the slot is [`LazyState::Ready`].
    pub fn ready(mut self, f: impl FnOnce(&'a T) -> El) -> Self {
        if self.built.is_none()
            && let LazyState::Ready(value) = self.slot.state()
        {
            self.built = Some(f(value));
        }
        self
    }

    /// Returns the matched [`El`] (wrapped in the configured [`Self::region`] landmark when set),
    /// or an empty [`crate::el()`] if no branch matched.
    pub fn finish(self) -> El {
        let busy = self.slot.is_loading()
            || (self.slot.is_idle() && self.built.is_some() && !self.matched_idle_branch);
        let mut out = if let Some((key, label, role)) = self.region {
            let mut wrap = crate::el()
                .key(key)
                .w_full()
                .role(role)
                .label(label)
                .busy(busy);
            if let Some(child) = self.built {
                wrap = wrap.child(child);
            }
            wrap
        } else {
            self.built.unwrap_or_else(crate::el)
        };
        if let Some((attempt, text, how)) = self.announce {
            out.set_settle_announce(attempt, text, how);
        }
        out
    }
}

impl<T, E> From<LazyView<'_, T, E>> for El {
    fn from(view: LazyView<'_, T, E>) -> Self {
        view.finish()
    }
}

#[cfg(test)]
mod tests;