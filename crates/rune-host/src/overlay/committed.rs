//! One-shot [`OverlayHandle::after_committed`](crate::OverlayHandle::after_committed) coordination
//! inside [`OverlayCore`](super::OverlayCore).
//!
//! Reports when an overlay's latest state has been committed to its native surface, even when a
//! Wayland compositor covers a layer-shell surface and stops sending `wl_surface.frame` callbacks:
//!
//! - If the overlay is already shown, clean, idle, and committed, callbacks run on the next
//!   event-loop turn with [`CommittedOutcome::Committed`] without forcing a redraw. If state
//!   becomes dirty before delivery, the batch promotes to `WaitingCommit` so `&mut T` is never
//!   ahead of the committed buffer when `Committed` fires.
//! - If the overlay needs a commit while shown (including while a Wayland layer surface awaits its
//!   initial configure or resize configure), callbacks wait in `WaitingCommit` until the buffer
//!   commits (`CommittedNextTurn`), then fire `Committed` on the next turn.
//! - On a covered Wayland layer-shell surface awaiting `wl_surface.frame`, non-blocking
//!   presentation modes (`Mailbox` and `Immediate`) perform one commit without keeping animations
//!   spinning; blocking FIFO modes (`Fifo`, `AutoVsync`, `FifoRelaxed`, `AutoNoVsync`) resolve
//!   immediately with [`CommittedOutcome::NotCommitted`] instead of stalling the event loop.
//! - Hiding, closing, becoming occluded on macOS, losing the surface/output or GPU, or queueing
//!   while not drawing resolves unanswered callbacks with [`CommittedOutcome::NotCommitted`].

/// Outcome passed to [`OverlayHandle::after_committed`](crate::OverlayHandle::after_committed).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommittedOutcome {
    /// The overlay's latest state has been committed to its native surface.
    Committed,
    /// The overlay could not commit its latest state before hiding, closing, becoming occluded,
    /// losing its surface or GPU, or waiting on a blocking Wayland presentation mode while
    /// covered.
    NotCommitted,
}

impl CommittedOutcome {
    /// Returns `true` when the overlay's latest state was committed.
    #[inline]
    pub const fn is_committed(self) -> bool {
        matches!(self, Self::Committed)
    }

    /// Returns `true` when the commit could not complete.
    #[inline]
    pub const fn is_not_committed(self) -> bool {
        matches!(self, Self::NotCommitted)
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::collections::VecDeque;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::*;

/// Maximum pending `after_committed` batches tracked per overlay, matching
/// [`crate::frame::after_presented::MAX_PENDING`].
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub const MAX_PENDING: usize = 64;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Batch {
    /// Overlay was already shown, clean, and committed when queued; delivers `Committed` on the
    /// next event-loop turn unless state dirties before delivery (promoting to `WaitingCommit`).
    AlreadyCurrentNextTurn { ready: bool, ids: VecDeque<u64> },
    /// Waiting for a buffer commit (or unchanged-frame confirmation) on the overlay's surface.
    WaitingCommit { ids: VecDeque<u64> },
    /// A buffer commit completed during the current turn; delivers `Committed` on the next turn.
    CommittedNextTurn { ready: bool, ids: VecDeque<u64> },
}

/// Host-owned state machine tracking pending [`OverlayHandle::after_committed`] callback batches.
///
/// Empty by default with zero heap allocation when no callbacks are registered.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[doc(hidden)] pub struct AfterCommittedState {
    batches: VecDeque<Batch>,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl AfterCommittedState {
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.batches.is_empty()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.batches.len()
    }

    #[inline]
    #[doc(hidden)] pub fn has_waiting_commit(&self) -> bool {
        self.batches
            .iter()
            .any(|batch| matches!(batch, Batch::WaitingCommit { .. }))
    }

    #[inline]
    #[doc(hidden)] pub fn has_pending_next_turn(&self) -> bool {
        self.batches.iter().any(|batch| {
            matches!(
                batch,
                Batch::AlreadyCurrentNextTurn { .. } | Batch::CommittedNextTurn { .. }
            )
        })
    }

    /// Appends `batch`, evicting the oldest batch if [`MAX_PENDING`] is reached and returning any
    /// evicted callback IDs so the caller resolves them with [`CommittedOutcome::NotCommitted`].
    #[doc(hidden)] pub fn push(&mut self, batch: Batch) -> VecDeque<u64> {
        let empty = match &batch {
            Batch::AlreadyCurrentNextTurn { ids, .. }
            | Batch::WaitingCommit { ids }
            | Batch::CommittedNextTurn { ids, .. } => ids.is_empty(),
        };
        if empty {
            return VecDeque::new();
        }
        let evicted = if self.batches.len() >= MAX_PENDING {
            match self.batches.pop_front() {
                Some(
                    Batch::AlreadyCurrentNextTurn { ids, .. }
                    | Batch::WaitingCommit { ids }
                    | Batch::CommittedNextTurn { ids, .. },
                ) => ids,
                None => VecDeque::new(),
            }
        } else {
            VecDeque::new()
        };
        self.batches.push_back(batch);
        evicted
    }

    /// Marks every next-turn batch ready to deliver once a new event-loop turn starts.
    #[doc(hidden)] pub fn on_new_turn(&mut self) {
        for batch in &mut self.batches {
            match batch {
                Batch::AlreadyCurrentNextTurn { ready, .. }
                | Batch::CommittedNextTurn { ready, .. } => *ready = true,
                Batch::WaitingCommit { .. } => {}
            }
        }
    }

    /// Promotes every pending next-turn batch (`AlreadyCurrentNextTurn` or `CommittedNextTurn`)
    /// into `WaitingCommit` so callbacks never report `Committed` while `&mut T` holds newer,
    /// uncommitted changes ahead of the surface buffer.
    #[doc(hidden)] pub fn promote_next_turn_to_waiting(&mut self) -> bool {
        let mut promoted = false;
        for batch in &mut self.batches {
            if let Batch::AlreadyCurrentNextTurn { ids, .. }
            | Batch::CommittedNextTurn { ids, .. } = batch
            {
                let ids = std::mem::take(ids);
                *batch = Batch::WaitingCommit { ids };
                promoted = true;
            }
        }
        promoted
    }

    /// Advances every `WaitingCommit` batch to `CommittedNextTurn { ready: false }` after a
    /// visible surface commit succeeds.
    #[doc(hidden)] pub fn mark_waiting_committed(&mut self) -> bool {
        let mut any = false;
        for batch in &mut self.batches {
            if let Batch::WaitingCommit { ids } = batch {
                let ids = std::mem::take(ids);
                *batch = Batch::CommittedNextTurn { ready: false, ids };
                any = true;
            }
        }
        any
    }

    /// Pops the next ready callback ID in FIFO order from the frontmost ready next-turn batch,
    /// removing that batch once its IDs are exhausted. Delivering one callback at a time lets the
    /// host re-check intervening mutations or teardown before firing subsequent callbacks.
    #[doc(hidden)] pub fn pop_next_ready(&mut self) -> Option<u64> {
        for i in 0..self.batches.len() {
            let ready = matches!(
                self.batches[i],
                Batch::AlreadyCurrentNextTurn { ready: true, .. }
                    | Batch::CommittedNextTurn { ready: true, .. }
            );
            if !ready {
                continue;
            }
            let (id, empty) = match &mut self.batches[i] {
                Batch::AlreadyCurrentNextTurn { ids, .. }
                | Batch::CommittedNextTurn { ids, .. } => {
                    let id = ids.pop_front();
                    (id, ids.is_empty())
                }
                Batch::WaitingCommit { .. } => unreachable!(),
            };
            if empty {
                self.batches.remove(i);
            }
            if id.is_some() {
                return id;
            }
        }
        None
    }

    /// Drains every `WaitingCommit` batch as [`CommittedOutcome::NotCommitted`].
    #[doc(hidden)] pub fn fail_waiting(&mut self, out: &mut Vec<(u64, CommittedOutcome)>) {
        let mut i = 0;
        while i < self.batches.len() {
            if matches!(self.batches[i], Batch::WaitingCommit { .. }) {
                if let Some(Batch::WaitingCommit { ids }) = self.batches.remove(i) {
                    out.extend(
                        ids.into_iter()
                            .map(|id| (id, CommittedOutcome::NotCommitted)),
                    );
                }
            } else {
                i += 1;
            }
        }
    }

    /// Drains all batches as [`CommittedOutcome::NotCommitted`].
    #[doc(hidden)] pub fn fail_all(&mut self, out: &mut Vec<(u64, CommittedOutcome)>) {
        for batch in self.batches.drain(..) {
            let ids = match batch {
                Batch::AlreadyCurrentNextTurn { ids, .. }
                | Batch::WaitingCommit { ids }
                | Batch::CommittedNextTurn { ids, .. } => ids,
            };
            out.extend(
                ids.into_iter()
                    .map(|id| (id, CommittedOutcome::NotCommitted)),
            );
        }
    }

    /// Drains all `WaitingCommit` callback IDs for headless frame delivery.
    #[cfg_attr(
        not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn take_waiting_ids(&mut self) -> Vec<u64> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.batches.len() {
            if matches!(self.batches[i], Batch::WaitingCommit { .. }) {
                if let Some(Batch::WaitingCommit { ids }) = self.batches.remove(i) {
                    out.extend(ids);
                }
            } else {
                i += 1;
            }
        }
        out
    }

    /// Clears tracked batches without emitting outcomes (used during teardown when
    /// `cancel_all_after_committed` answers every stored callback directly).
    #[doc(hidden)] pub fn clear(&mut self) {
        self.batches.clear();
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl OverlayCore {
    /// True when new state, input, live values, font fallbacks, or pending Wayland configure
    /// work arrived since the last committed frame (does not include steady-state animation
    /// `!self.idle`, so animating overlays still deliver `CommittedNextTurn`).
    fn has_intervening_mutation(&self, app: &dyn OverlayApp) -> bool {
        let rt = app.rt();
        self.dirty
            || rt.stale()
            || rt.needs_commit()
            || rt.has_input_waiting()
            || rt.live_pending()
            || rt.text.async_fallbacks_ready()
            || self.has_pending_layer()
            || self.wayland_resize.is_pending()
            || self.has_staged_live_layer()
    }

    fn state_needs_commit(&self, app: &dyn OverlayApp) -> bool {
        !self.idle || app.compositor_animating() || self.has_intervening_mutation(app)
    }

    /// True when the overlay's latest state is already committed to its live visible surface and
    /// needs no redraw to satisfy [`OverlayHandle::after_committed`].
    #[doc(hidden)] pub fn is_current_state_committed(&self, app: &dyn OverlayApp) -> bool {
        if !self.presence.drawing()
            || (cfg!(target_os = "macos") && self.presence.occluded())
            || self.gpu.as_ref().is_some_and(|gpu| gpu.is_lost())
            || self.after_committed.has_waiting_commit()
        {
            return false;
        }
        #[cfg(target_os = "windows")]
        let has_cpu = self.cpu.is_some();
        #[cfg(not(target_os = "windows"))]
        let has_cpu = false;
        let (presented_once, layer_can_present) = if let Some(live) = self.surface.live() {
            #[cfg(all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            ))]
            let can_present = match &live.backing {
                Backing::Layer(layer) => layer.can_present(),
                _ => true,
            };
            #[cfg(not(all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )))]
            let can_present = true;
            (live.presented_once, can_present)
        } else if has_cpu {
            (true, true)
        } else {
            #[cfg(any(test, feature = "test-hooks"))]
            {
                (
                    self.test_presented_once,
                    self.test_layer_can_present.unwrap_or(true),
                )
            }
            #[cfg(not(any(test, feature = "test-hooks")))]
            {
                (false, false)
            }
        };
        presented_once && layer_can_present && !self.state_needs_commit(app)
    }

    /// Whether a Wayland layer surface awaiting an unreturned `wl_surface.frame` callback can
    /// safely perform one non-blocking commit (`Mailbox` or `Immediate` on a live layer).
    #[doc(hidden)] pub fn can_commit_past_layer_frame(&self) -> bool {
        if self.gpu.as_ref().is_some_and(|gpu| gpu.is_lost()) {
            return false;
        }
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        if let Some(live) = self.surface.live() {
            return matches!(&live.backing, Backing::Layer(layer) if layer.can_present())
                && draw::present_mode_commits_without_frame_callback(live.config.present_mode);
        }
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(mode) = self.test_present_mode {
            return self.test_layer_can_present.unwrap_or(true)
                && draw::present_mode_commits_without_frame_callback(mode);
        }
        false
    }

    /// Advances next-turn `after_committed` batches at the start of a new event-loop turn.
    #[doc(hidden)] pub fn after_committed_new_turn(&mut self) {
        self.after_committed.on_new_turn();
    }

    /// Drains newly queued `OverlayHandle::after_committed` callbacks after this turn's requests
    /// and visibility changes have applied, promoting any pending next-turn batch if state became
    /// dirty before delivery.
    #[doc(hidden)] pub fn sync_after_committed(&mut self, app: &mut dyn OverlayApp) {
        if !self.after_committed.is_empty()
            && self.has_intervening_mutation(app)
            && self.after_committed.promote_next_turn_to_waiting()
        {
            self.release_frame_hold();
        }
        let ids = app.take_after_committed();
        if ids.is_empty() {
            return;
        }
        if !self.presence.drawing() {
            let outcomes = ids
                .into_iter()
                .map(|id| (id, CommittedOutcome::NotCommitted))
                .collect();
            self.deliver_after_committed(app, outcomes);
            return;
        }
        let ids = VecDeque::from(ids);
        let (batch, wake_next) = if self.is_current_state_committed(app) {
            (
                Batch::AlreadyCurrentNextTurn { ready: false, ids },
                true,
            )
        } else {
            self.release_frame_hold();
            (Batch::WaitingCommit { ids }, false)
        };
        let evicted = self.after_committed.push(batch);
        if wake_next {
            self.shared.wake();
        }
        if !evicted.is_empty() {
            let outcomes = evicted
                .into_iter()
                .map(|id| (id, CommittedOutcome::NotCommitted))
                .collect();
            self.deliver_after_committed(app, outcomes);
        }
    }

    /// Records the result of a visible frame commit for all `WaitingCommit` batches.
    #[doc(hidden)] pub fn note_overlay_committed(
        &mut self,
        app: &mut dyn OverlayApp,
        prewarm: bool,
        ok: bool,
    ) {
        if prewarm || !self.after_committed.has_waiting_commit() {
            return;
        }
        if ok {
            if self.after_committed.mark_waiting_committed() {
                self.shared.wake();
            }
        } else {
            self.fail_waiting_after_committed(app);
        }
    }

    /// Promotes any pending next-turn batch (`AlreadyCurrentNextTurn` or `CommittedNextTurn`)
    /// if state dirtied before delivery, then delivers ready next-turn `after_committed`
    /// callbacks one by one on the UI thread, re-checking intervening mutations and teardown
    /// after each callback so a later callback never observes an earlier callback's uncommitted
    /// state as `Committed`.
    #[doc(hidden)] pub fn poll_after_committed(&mut self, app: &mut dyn OverlayApp) {
        while !self.after_committed.is_empty() {
            if self.closed || self.gpu_loss_failed() {
                self.close_after_committed(app);
                return;
            }
            if !self.presence.drawing() {
                self.fail_after_committed(app);
                return;
            }
            if self.has_intervening_mutation(app) {
                if self.after_committed.promote_next_turn_to_waiting() {
                    self.release_frame_hold();
                }
                return;
            }
            let Some(id) = self.after_committed.pop_next_ready() else {
                return;
            };
            self.deliver_after_committed(app, vec![(id, CommittedOutcome::Committed)]);
        }
    }

    /// Resolves every `WaitingCommit` batch with [`CommittedOutcome::NotCommitted`].
    #[doc(hidden)] pub fn fail_waiting_after_committed(&mut self, app: &mut dyn OverlayApp) {
        if self.after_committed.is_empty() {
            return;
        }
        let mut completed = Vec::new();
        self.after_committed.fail_waiting(&mut completed);
        if !completed.is_empty() {
            self.deliver_after_committed(app, completed);
        }
    }

    /// Resolves every tracked `after_committed` batch with [`CommittedOutcome::NotCommitted`].
    #[doc(hidden)] pub fn fail_after_committed(&mut self, app: &mut dyn OverlayApp) {
        if self.after_committed.is_empty() {
            return;
        }
        let mut completed = Vec::new();
        self.after_committed.fail_all(&mut completed);
        if !completed.is_empty() {
            self.deliver_after_committed(app, completed);
        }
    }

    /// Closes `OverlayHandle::after_committed` and resolves every unanswered callback (tracked or
    /// still in the shared handle queue) with [`CommittedOutcome::NotCommitted`] before teardown.
    #[doc(hidden)] pub fn close_after_committed(&mut self, app: &mut dyn OverlayApp) {
        self.after_committed.clear();
        let _ = app.close_after_committed();
        app.cancel_all_after_committed();
    }

    /// Runs `completed` callbacks on the UI thread in order and flushes any `Tx` side effects.
    /// When the overlay is shown and resting, triggers a quiet check so callbacks that do not
    /// change the view skip a redundant GPU draw while callbacks that mutate state repaint,
    /// matching [`OverlayCore::deliver_after_presented`].
    #[doc(hidden)] pub fn deliver_after_committed(
        &mut self,
        app: &mut dyn OverlayApp,
        completed: Vec<(u64, CommittedOutcome)>,
    ) {
        let mut any = false;
        for (id, outcome) in completed {
            any |= app.deliver_after_committed(id, outcome);
        }
        if !any {
            return;
        }
        self.clipboard.flush_core(app.rt_mut());
        let close_requested = matches!(
            app.rt_mut().shell_request.take(),
            Some(crate::el::Shell::Close)
        );
        if !close_requested {
            self.open_popup(app);
            self.open_file_dialog(app);
        }
        app.rt_mut().schedule_pending_wakes();
        self.take_window_requests(app.rt_mut());
        if close_requested {
            self.hide(app);
            return;
        }
        if self.presence.drawing() {
            self.quiet.step(frame::QuietEvent::TimerDue {
                resting: self.idle && !self.dirty,
            });
            self.dirty = true;
            self.release_frame_hold();
        } else {
            self.dirty = true;
            if self.retained() && app.rt().needs_commit() {
                self.hidden_pace.changed(crate::time::now());
            }
        }
    }
}

#[cfg(all(test, not(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))))]
#[path = "committed_deque_tests.rs"]
mod deque_tests;
