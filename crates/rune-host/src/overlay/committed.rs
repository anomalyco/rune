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
//! - Hiding, closing, becoming occluded, losing the surface/output or GPU, or queueing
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
use rune_el::runtime_pods::frame::InlineU64s;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::*;

/// Maximum pending `after_committed` batches tracked per overlay, matching
/// [`crate::frame::after_presented::MAX_PENDING`].
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub const MAX_PENDING: usize = 64;

/// Maximum `batches` ring capacity kept once empty; larger spikes release back to `0`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
const MAX_RETAINED_BATCHES_CAP: usize = 8;

/// Maximum pooled `completed_scratch` capacity retained across multi-item deliveries.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
const MAX_RETAINED_COMPLETED_CAP: usize = 64;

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

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Debug, PartialEq, Eq)]
enum StoredBatch {
    AlreadyCurrentNextTurn { ready: bool, ids: InlineU64s },
    WaitingCommit { ids: InlineU64s },
    CommittedNextTurn { ready: bool, ids: InlineU64s },
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
fn inline_from_deque(mut ids: VecDeque<u64>) -> InlineU64s {
    if ids.len() <= 2 {
        let mut out = InlineU64s::new();
        while let Some(id) = ids.pop_front() {
            out.push_back(id);
        }
        out
    } else {
        InlineU64s::from_vec(Vec::from(ids))
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
fn extend_not_committed(ids: &InlineU64s, out: &mut Vec<(u64, CommittedOutcome)>) {
    out.reserve(ids.len());
    ids.for_each(|id| out.push((id, CommittedOutcome::NotCommitted)));
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl StoredBatch {
    #[inline]
    fn from_batch(batch: Batch) -> Self {
        match batch {
            Batch::AlreadyCurrentNextTurn { ready, ids } => Self::AlreadyCurrentNextTurn {
                ready,
                ids: inline_from_deque(ids),
            },
            Batch::WaitingCommit { ids } => Self::WaitingCommit {
                ids: inline_from_deque(ids),
            },
            Batch::CommittedNextTurn { ready, ids } => Self::CommittedNextTurn {
                ready,
                ids: inline_from_deque(ids),
            },
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        match self {
            Self::AlreadyCurrentNextTurn { ids, .. }
            | Self::WaitingCommit { ids }
            | Self::CommittedNextTurn { ids, .. } => ids.is_empty(),
        }
    }

    #[inline]
    fn into_ids(self) -> InlineU64s {
        match self {
            Self::AlreadyCurrentNextTurn { ids, .. }
            | Self::WaitingCommit { ids }
            | Self::CommittedNextTurn { ids, .. } => ids,
        }
    }
}

/// Host-owned state machine tracking pending [`OverlayHandle::after_committed`] callback batches.
///
/// Empty by default with zero heap allocation when no callbacks are registered.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[doc(hidden)] pub struct AfterCommittedState {
    batches: VecDeque<StoredBatch>,
    completed_scratch: Vec<(u64, CommittedOutcome)>,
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
    fn maybe_shrink_batches(&mut self) {
        if self.batches.is_empty() && self.batches.capacity() > MAX_RETAINED_BATCHES_CAP {
            self.batches = VecDeque::new();
        }
    }

    #[inline]
    fn take_completed_scratch(&mut self) -> Vec<(u64, CommittedOutcome)> {
        let mut buf = std::mem::take(&mut self.completed_scratch);
        buf.clear();
        buf
    }

    #[inline]
    fn recycle_completed_scratch(&mut self, mut buf: Vec<(u64, CommittedOutcome)>) {
        buf.clear();
        if buf.capacity() > MAX_RETAINED_COMPLETED_CAP {
            buf.shrink_to(MAX_RETAINED_COMPLETED_CAP);
            if buf.capacity() > MAX_RETAINED_COMPLETED_CAP {
                return;
            }
        }
        if buf.capacity() > 0 && buf.capacity() >= self.completed_scratch.capacity() {
            self.completed_scratch = buf;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn has_waiting_commit(&self) -> bool {
        self.batches
            .iter()
            .any(|batch| matches!(batch, StoredBatch::WaitingCommit { .. }))
    }

    #[inline]
    #[doc(hidden)] pub fn has_pending_next_turn(&self) -> bool {
        self.batches.iter().any(|batch| {
            matches!(
                batch,
                StoredBatch::AlreadyCurrentNextTurn { .. } | StoredBatch::CommittedNextTurn { .. }
            )
        })
    }

    fn push_stored(&mut self, batch: StoredBatch) -> InlineU64s {
        if batch.is_empty() {
            return InlineU64s::new();
        }
        let evicted = if self.batches.len() >= MAX_PENDING {
            self.batches
                .pop_front()
                .map_or_else(InlineU64s::new, StoredBatch::into_ids)
        } else {
            InlineU64s::new()
        };
        self.batches.push_back(batch);
        evicted
    }

    /// Appends `batch`, evicting the oldest batch if [`MAX_PENDING`] is reached and returning any
    /// evicted callback IDs so the caller resolves them with [`CommittedOutcome::NotCommitted`].
    #[doc(hidden)] pub fn push(&mut self, batch: Batch) -> VecDeque<u64> {
        let evicted = self.push_stored(StoredBatch::from_batch(batch));
        if evicted.is_empty() {
            VecDeque::new()
        } else {
            VecDeque::from(evicted.into_vec())
        }
    }

    /// Marks every next-turn batch ready to deliver once a new event-loop turn starts.
    #[doc(hidden)] pub fn on_new_turn(&mut self) {
        for batch in &mut self.batches {
            match batch {
                StoredBatch::AlreadyCurrentNextTurn { ready, .. }
                | StoredBatch::CommittedNextTurn { ready, .. } => *ready = true,
                StoredBatch::WaitingCommit { .. } => {}
            }
        }
    }

    /// Promotes every pending next-turn batch (`AlreadyCurrentNextTurn` or `CommittedNextTurn`)
    /// into `WaitingCommit` so callbacks never report `Committed` while `&mut T` holds newer,
    /// uncommitted changes ahead of the surface buffer.
    #[doc(hidden)] pub fn promote_next_turn_to_waiting(&mut self) -> bool {
        let mut promoted = false;
        for batch in &mut self.batches {
            if let StoredBatch::AlreadyCurrentNextTurn { ids, .. }
            | StoredBatch::CommittedNextTurn { ids, .. } = batch
            {
                let ids = std::mem::take(ids);
                *batch = StoredBatch::WaitingCommit { ids };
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
            if let StoredBatch::WaitingCommit { ids } = batch {
                let ids = std::mem::take(ids);
                *batch = StoredBatch::CommittedNextTurn { ready: false, ids };
                any = true;
            }
        }
        any
    }

    /// Pops the next ready callback ID in FIFO order from the frontmost ready next-turn batch,
    /// removing that batch once its IDs are exhausted. Delivering one callback at a time lets the
    /// host re-check intervening mutations or teardown before firing subsequent callbacks.
    #[doc(hidden)] pub fn pop_next_ready(&mut self) -> Option<u64> {
        let mut i = 0;
        while i < self.batches.len() {
            let (id, empty) = match &mut self.batches[i] {
                StoredBatch::AlreadyCurrentNextTurn { ready: true, ids }
                | StoredBatch::CommittedNextTurn { ready: true, ids } => {
                    let id = ids.pop_front();
                    (id, ids.is_empty())
                }
                StoredBatch::AlreadyCurrentNextTurn { ready: false, .. }
                | StoredBatch::CommittedNextTurn { ready: false, .. }
                | StoredBatch::WaitingCommit { .. } => {
                    i += 1;
                    continue;
                }
            };
            if empty {
                self.batches.remove(i);
                self.maybe_shrink_batches();
            } else {
                i += 1;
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
            if matches!(self.batches[i], StoredBatch::WaitingCommit { .. }) {
                if let Some(StoredBatch::WaitingCommit { ids }) = self.batches.remove(i) {
                    extend_not_committed(&ids, out);
                }
            } else {
                i += 1;
            }
        }
        self.maybe_shrink_batches();
    }

    /// Drains all batches as [`CommittedOutcome::NotCommitted`].
    #[doc(hidden)] pub fn fail_all(&mut self, out: &mut Vec<(u64, CommittedOutcome)>) {
        for batch in self.batches.drain(..) {
            let ids = batch.into_ids();
            extend_not_committed(&ids, out);
        }
        self.maybe_shrink_batches();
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
            if matches!(self.batches[i], StoredBatch::WaitingCommit { .. }) {
                if let Some(StoredBatch::WaitingCommit { ids }) = self.batches.remove(i) {
                    out.reserve(ids.len());
                    ids.for_each(|id| out.push(id));
                }
            } else {
                i += 1;
            }
        }
        self.maybe_shrink_batches();
        out
    }

    /// Clears tracked batches without emitting outcomes (used during teardown when
    /// `cancel_all_after_committed` answers every stored callback directly).
    #[doc(hidden)] pub fn clear(&mut self) {
        self.batches.clear();
        self.maybe_shrink_batches();
        self.completed_scratch.clear();
        if self.completed_scratch.capacity() > MAX_RETAINED_COMPLETED_CAP {
            self.completed_scratch = Vec::new();
        }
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
            || self.presence.occluded()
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
            if let [id] = ids.as_slice() {
                self.deliver_after_committed(app, &[(*id, CommittedOutcome::NotCommitted)]);
                return;
            }
            let mut completed = self.after_committed.take_completed_scratch();
            completed.reserve(ids.len());
            for id in ids {
                completed.push((id, CommittedOutcome::NotCommitted));
            }
            self.deliver_after_committed(app, &completed);
            self.after_committed.recycle_completed_scratch(completed);
            return;
        }
        let ids = InlineU64s::from_vec(ids);
        let (batch, wake_next) = if self.is_current_state_committed(app) {
            (
                StoredBatch::AlreadyCurrentNextTurn { ready: false, ids },
                true,
            )
        } else {
            self.release_frame_hold();
            (StoredBatch::WaitingCommit { ids }, false)
        };
        let evicted = self.after_committed.push_stored(batch);
        if wake_next {
            self.shared.wake();
        }
        if !evicted.is_empty() {
            let mut completed = self.after_committed.take_completed_scratch();
            extend_not_committed(&evicted, &mut completed);
            self.deliver_after_committed(app, &completed);
            self.after_committed.recycle_completed_scratch(completed);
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
            self.deliver_after_committed(app, &[(id, CommittedOutcome::Committed)]);
        }
    }

    /// Resolves every `WaitingCommit` batch with [`CommittedOutcome::NotCommitted`].
    #[doc(hidden)] pub fn fail_waiting_after_committed(&mut self, app: &mut dyn OverlayApp) {
        if self.after_committed.is_empty() {
            return;
        }
        let mut completed = self.after_committed.take_completed_scratch();
        self.after_committed.fail_waiting(&mut completed);
        if !completed.is_empty() {
            self.deliver_after_committed(app, &completed);
        }
        self.after_committed.recycle_completed_scratch(completed);
    }

    /// Resolves every tracked `after_committed` batch with [`CommittedOutcome::NotCommitted`].
    #[doc(hidden)] pub fn fail_after_committed(&mut self, app: &mut dyn OverlayApp) {
        if self.after_committed.is_empty() {
            return;
        }
        let mut completed = self.after_committed.take_completed_scratch();
        self.after_committed.fail_all(&mut completed);
        if !completed.is_empty() {
            self.deliver_after_committed(app, &completed);
        }
        self.after_committed.recycle_completed_scratch(completed);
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
        completed: &[(u64, CommittedOutcome)],
    ) {
        let mut any = false;
        for &(id, outcome) in completed {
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
        self.begin_drag_out(app.rt_mut());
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

#[cfg(all(test, not(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))))]
#[path = "committed_fast_tests.rs"]
mod fast_tests;
