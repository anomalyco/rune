use std::collections::VecDeque;
use std::rc::Rc;
pub use rune_el::frame::after_presented::PresentedOutcome;
pub(crate) use rune_el::frame::after_presented::{AfterPresentedFn, AfterPresentedRequest, MAX_PENDING, MAX_WAYLAND_DISCARD_RETRIES};


mod inline_ids;
pub(crate) use inline_ids::InlineU64s;

/// Per-runtime queue of pending and in-flight `after_presented` callbacks owned by `HostState`.
#[derive(Default)]
pub(crate) struct AfterPresentedQueue {
    next_id: u64,
    pending: InlineU64s,
    callbacks: VecDeque<(u64, AfterPresentedFn)>,
}

impl AfterPresentedQueue {
    pub(crate) fn enqueue(&mut self, request: AfterPresentedRequest) {
        let Some(f) = request.take() else { return };
        self.enqueue_fn(f);
    }

    pub(crate) fn enqueue_fn(&mut self, f: AfterPresentedFn) {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.pending.push_back(id);
        self.callbacks.push_back((id, f));
    }

    #[inline]
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Claims all pending callback IDs inline with zero heap allocation in the common case.
    #[inline]
    pub(crate) fn take_pending_inline(&mut self) -> InlineU64s {
        std::mem::take(&mut self.pending)
    }

    /// Claims all pending callback IDs for the frame about to be presented.
    pub(crate) fn take_pending(&mut self) -> Vec<u64> {
        self.take_pending_inline().into_vec()
    }

    pub(crate) fn take_callback(&mut self, id: u64) -> Option<AfterPresentedFn> {
        let pos = self.callbacks.iter().position(|(cb_id, _)| *cb_id == id)?;
        self.callbacks.remove(pos).map(|(_, f)| f)
    }

    /// Drains all unpresented pending entries and returns the IDs of every still-unanswered
    /// callback (pending and in-flight) so teardown answers every one once.
    pub(crate) fn take_all_unanswered_ids(&mut self) -> Vec<u64> {
        self.pending.clear();
        self.callbacks.iter().map(|(id, _)| *id).collect()
    }

    pub(crate) fn len_callbacks(&self) -> usize {
        self.callbacks.len()
    }

    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.callbacks.clear();
    }
}

/// How one committed frame's `after_presented` callbacks wait for presentation confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum WaitKind {
    /// Waiting for Wayland `wp_presentation_feedback` sequence `seq`.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    WaylandPresentation(u64),
    /// Waiting for Wayland layer-shell `wl_surface.frame` callback `id` (`Presented(None)`).
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    WaylandFrame(u64),
    /// Waiting for a platform drawable sequence (macOS Metal or Windows DXGI).
    #[cfg_attr(not(any(test, target_os = "macos", target_os = "windows")), allow(dead_code))]
    Drawable(u64),
    /// Waiting for the next event-loop turn after `present` returned (`Presented(None)`).
    NextTurn { ready: bool },
}

/// Chooses the Wayland presentation wait strategy for one committed frame: `wp_presentation`
/// when available, otherwise `wl_surface.frame`, or `None` (discard immediately) when neither
/// could be requested.
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub(crate) fn wayland_layer_wait(wp_seq: Option<u64>, wl_frame_id: Option<u64>) -> Option<WaitKind> {
    if let Some(seq) = wp_seq {
        Some(WaitKind::WaylandPresentation(seq))
    } else {
        wl_frame_id.map(WaitKind::WaylandFrame)
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum TrackedWait {
    /// Waiting on one or more Wayland `wp_presentation_feedback` sequences on a live, shown
    /// surface. Superseding commits on the same shown surface append their sequence so a
    /// `discarded` event for the superseded commit carries the batch forward rather than firing
    /// `PresentedOutcome::Discarded`, while `presented` on the original sequence still completes
    /// immediately if it already scanned out.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    WaylandPresentation { seqs: InlineU64s, retries: u8 },
    /// A shown surface's `wp_presentation_feedback` was discarded without a pre-armed
    /// superseding sequence; eligible for at most [`MAX_WAYLAND_DISCARD_RETRIES`] automatic
    /// follow-up commit attempts while shown, then stays quietly pending until the surface's next
    /// real commit arms fresh feedback (or hide/close/surface-loss calls `discard_all`).
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    WaylandPresentationAwaitingCommit { retries: u8 },
    /// Waiting for Wayland layer-shell `wl_surface.frame` callback `id` (`Presented(None)`).
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    WaylandFrame(u64),
    /// Waiting for one or more platform drawable sequences (macOS Metal or Windows DXGI) on a
    /// live, shown surface. Superseding commits on the same shown surface append their drawable
    /// sequence so a skipped/superseded drawable (`presentedTime == 0.0`) carries the batch
    /// forward to the newer drawable instead of firing a false `PresentedOutcome::Discarded`,
    /// while `Presented(_)` on any tracked sequence completes immediately and discarding the last
    /// tracked sequence reports `PresentedOutcome::Discarded`.
    #[cfg_attr(not(any(test, target_os = "macos", target_os = "windows")), allow(dead_code))]
    Drawable { seqs: InlineU64s, surface_gen: u64 },
    /// Waiting for the next event-loop turn after `present` returned (`Presented(None)`).
    NextTurn { ready: bool },
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl TrackedWait {
    fn from_wait(wait: WaitKind, surface_gen: u64) -> Self {
        match wait {
            WaitKind::WaylandPresentation(seq) => Self::WaylandPresentation { seqs: InlineU64s::from_one(seq), retries: 0 },
            WaitKind::WaylandFrame(id) => Self::WaylandFrame(id),
            WaitKind::Drawable(seq) => Self::Drawable { seqs: InlineU64s::from_one(seq), surface_gen },
            WaitKind::NextTurn { ready } => Self::NextTurn { ready },
        }
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct InFlight {
    wait: TrackedWait,
    ids: InlineU64s,
}

/// Host-owned tracker mapping committed frames to their pending `after_presented` callback IDs.
///
/// Empty by default with zero heap allocation when no callbacks are registered.
#[derive(Default)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct AfterPresentedTracker {
    in_flight: VecDeque<InFlight>,
    surface_gen: u64,
    completed_scratch: Vec<(u64, PresentedOutcome)>,
    #[cfg(target_os = "macos")]
    outcomes_scratch: Vec<(u64, PresentedOutcome)>,
    #[cfg(target_os = "macos")]
    raw_callbacks_scratch: Vec<(u64, Option<crate::time::Instant>)>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl AfterPresentedTracker {
    /// Takes the pooled completion buffer (preserving heap capacity across steady-state frames).
    #[inline]
    pub(crate) fn take_completed_scratch(&mut self) -> Vec<(u64, PresentedOutcome)> {
        let mut buf = std::mem::take(&mut self.completed_scratch);
        buf.clear();
        buf
    }

    /// Returns a completion buffer to the pool (bounded to avoid retaining spike capacity).
    #[inline]
    pub(crate) fn recycle_completed_scratch(&mut self, mut buf: Vec<(u64, PresentedOutcome)>) {
        buf.clear();
        if buf.capacity() > 0 && buf.capacity() <= 64 && buf.capacity() >= self.completed_scratch.capacity() {
            self.completed_scratch = buf;
        }
    }

    #[cfg(target_os = "macos")]
    #[inline]
    pub(crate) fn take_outcomes_scratch(&mut self) -> Vec<(u64, PresentedOutcome)> {
        let mut buf = std::mem::take(&mut self.outcomes_scratch);
        buf.clear();
        buf
    }

    #[cfg(target_os = "macos")]
    #[inline]
    pub(crate) fn recycle_outcomes_scratch(&mut self, mut buf: Vec<(u64, PresentedOutcome)>) {
        buf.clear();
        if buf.capacity() > 0 && buf.capacity() <= 64 && buf.capacity() >= self.outcomes_scratch.capacity() {
            self.outcomes_scratch = buf;
        }
    }

    #[cfg(target_os = "macos")]
    #[inline]
    pub(crate) fn take_raw_callbacks_scratch(&mut self) -> Vec<(u64, Option<crate::time::Instant>)> {
        let mut buf = std::mem::take(&mut self.raw_callbacks_scratch);
        buf.clear();
        buf
    }

    #[cfg(target_os = "macos")]
    #[inline]
    pub(crate) fn recycle_raw_callbacks_scratch(&mut self, mut buf: Vec<(u64, Option<crate::time::Instant>)>) {
        buf.clear();
        if buf.capacity() > 0 && buf.capacity() <= 64 && buf.capacity() >= self.raw_callbacks_scratch.capacity() {
            self.raw_callbacks_scratch = buf;
        }
    }

    /// Zero-allocation inline push for `ids` waiting on `wait`.
    pub(crate) fn push_inline(&mut self, wait: WaitKind, ids: InlineU64s) -> InlineU64s {
        if ids.is_empty() {
            return InlineU64s::new();
        }
        let evicted = if self.in_flight.len() >= MAX_PENDING {
            self.in_flight.pop_front().map_or_else(InlineU64s::new, |old| old.ids)
        } else {
            InlineU64s::new()
        };
        self.in_flight.push_back(InFlight { wait: TrackedWait::from_wait(wait, self.surface_gen), ids });
        evicted
    }

    /// Records `ids` as waiting on `wait`. If the queue exceeds [`MAX_PENDING`], evicts the oldest
    /// batch and returns its IDs so the caller can report [`PresentedOutcome::Discarded`].
    pub(crate) fn push(&mut self, wait: WaitKind, ids: Vec<u64>) -> Vec<u64> {
        self.push_inline(wait, InlineU64s::from_vec(ids)).into_vec()
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.in_flight.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.in_flight.len()
    }

    /// True while any Wayland `wp_presentation` batch is pending (either actively waiting on
    /// in-flight feedback sequences or awaiting the surface's next commit to re-arm feedback).
    #[inline]
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn has_pending_wayland_presentation(&self) -> bool {
        self.in_flight.iter().any(|entry| {
            matches!(
                entry.wait,
                TrackedWait::WaylandPresentation { .. }
                    | TrackedWait::WaylandPresentationAwaitingCommit { .. }
            )
        })
    }

    /// True while at least one Wayland `wp_presentation_feedback` object is currently in flight
    /// for a tracked batch and should be polled on the display connection.
    #[inline]
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn has_in_flight_wayland_presentation(&self) -> bool {
        self.in_flight
            .iter()
            .any(|entry| matches!(entry.wait, TrackedWait::WaylandPresentation { .. }))
    }

    /// Attaches a fresh `wp_presentation_feedback` sequence `seq` from a superseding commit on
    /// the same shown Wayland surface to every pending Wayland presentation batch (both in-flight
    /// and awaiting-next-commit).
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn rearm_wayland_presentation(&mut self, seq: u64) {
        for entry in &mut self.in_flight {
            match &mut entry.wait {
                TrackedWait::WaylandPresentation { seqs, .. } => {
                    if !seqs.contains(&seq) {
                        if seqs.len() >= MAX_PENDING {
                            seqs.pop_front();
                        }
                        seqs.push_back(seq);
                    }
                }
                TrackedWait::WaylandPresentationAwaitingCommit { retries } => {
                    let retries = *retries;
                    entry.wait = TrackedWait::WaylandPresentation { seqs: InlineU64s::from_one(seq), retries };
                }
                TrackedWait::WaylandFrame(_)
                | TrackedWait::Drawable { .. }
                | TrackedWait::NextTurn { .. } => {}
            }
        }
    }

    /// Claims one bounded follow-up commit retry when no Wayland `wp_presentation_feedback`
    /// sequence is currently in flight and at least one batch is waiting in
    /// `WaylandPresentationAwaitingCommit` with `retries < MAX_WAYLAND_DISCARD_RETRIES`.
    ///
    /// Increments `retries` on every awaiting batch with budget remaining so a single follow-up
    /// commit serves all awaiting batches and no batch retries more than once.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn claim_wayland_discard_retry(&mut self) -> bool {
        if self.has_in_flight_wayland_presentation() {
            return false;
        }
        let mut claimed = false;
        for entry in &mut self.in_flight {
            if let TrackedWait::WaylandPresentationAwaitingCommit { retries } = &mut entry.wait
                && *retries < MAX_WAYLAND_DISCARD_RETRIES
            {
                *retries += 1;
                claimed = true;
            }
        }
        claimed
    }

    #[inline]
    pub(crate) fn has_pending_drawable(&self) -> bool {
        self.in_flight.iter().any(|entry| matches!(entry.wait, TrackedWait::Drawable { .. }))
    }

    /// Highest pending platform drawable sequence registered across in-flight drawable waits.
    #[cfg(target_os = "macos")]
    pub(crate) fn max_pending_drawable_seq(&self) -> Option<u64> {
        let mut best: Option<u64> = None;
        for entry in &self.in_flight {
            if let TrackedWait::Drawable { seqs, .. } = &entry.wait {
                seqs.for_each(|seq| {
                    best = Some(best.map_or(seq, |prev| prev.max(seq)));
                });
            }
        }
        best
    }

    /// Attaches a superseding platform drawable sequence `seq` from a newly submitted frame on a
    /// live, shown surface to every pending `Drawable` batch so a skipped earlier drawable
    /// (`presentedTime == 0.0`) carries the batch forward onto `seq` instead of reporting a false
    /// `PresentedOutcome::Discarded`.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub(crate) fn rearm_drawable(&mut self, seq: u64) {
        let current_gen = self.surface_gen;
        for entry in &mut self.in_flight {
            if let TrackedWait::Drawable { seqs, surface_gen } = &mut entry.wait
                && *surface_gen == current_gen
                && !seqs.contains(&seq)
            {
                if seqs.len() >= MAX_PENDING {
                    seqs.pop_front();
                }
                seqs.push_back(seq);
            }
        }
    }

    /// Marks every in-flight `NextTurn` entry ready to deliver once a new event-loop turn begins.
    pub(crate) fn on_new_turn(&mut self) {
        for entry in &mut self.in_flight {
            if let TrackedWait::NextTurn { ready } = &mut entry.wait {
                *ready = true;
            }
        }
    }

    /// Drains all `NextTurn { ready: true }` entries as `Presented(None)`.
    pub(crate) fn take_ready_next_turn(&mut self, out: &mut Vec<(u64, PresentedOutcome)>) {
        let mut i = 0;
        while i < self.in_flight.len() {
            if matches!(self.in_flight[i].wait, TrackedWait::NextTurn { ready: true }) {
                if let Some(entry) = self.in_flight.remove(i) {
                    entry.ids.extend_outcomes(PresentedOutcome::Presented(None), out);
                }
            } else {
                i += 1;
            }
        }
    }

    /// Applies a Wayland `wp_presentation_feedback` outcome for `seq` on a live, shown surface.
    ///
    /// `Presented(_)` completes every batch tracking `seq` immediately. `Discarded` only removes
    /// `seq` from matching batches (leaving them waiting on any superseding sequence, or on the
    /// next commit if none was pre-armed) so `PresentedOutcome::Discarded` is reserved for hide,
    /// close, or surface/GPU loss.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn complete_wayland_presentation(
        &mut self,
        seq: u64,
        outcome: PresentedOutcome,
        out: &mut Vec<(u64, PresentedOutcome)>,
    ) {
        let mut i = 0;
        while i < self.in_flight.len() {
            let matched = matches!(
                &self.in_flight[i].wait,
                TrackedWait::WaylandPresentation { seqs, .. } if seqs.contains(&seq)
            );
            if !matched {
                i += 1;
                continue;
            }
            match outcome {
                PresentedOutcome::Presented(_) => {
                    if let Some(entry) = self.in_flight.remove(i) {
                        entry.ids.extend_outcomes(outcome, out);
                    }
                }
                PresentedOutcome::Discarded => {
                    if let TrackedWait::WaylandPresentation { seqs, retries } = &mut self.in_flight[i].wait {
                        seqs.retain(|s| s != seq);
                        if seqs.is_empty() {
                            let retries = *retries;
                            self.in_flight[i].wait = TrackedWait::WaylandPresentationAwaitingCommit { retries };
                        }
                    }
                    i += 1;
                }
            }
        }
    }

    /// Re-arms every batch waiting on a Wayland layer-shell `wl_surface.frame` fallback callback
    /// onto `frame_id` after a superseding commit replaces the surface's outstanding frame
    /// callback object.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn rearm_wayland_frame(&mut self, frame_id: u64) {
        for entry in &mut self.in_flight {
            if let TrackedWait::WaylandFrame(id) = &mut entry.wait {
                *id = frame_id;
            }
        }
    }

    /// Completes any batch waiting on Wayland layer-shell `wl_surface.frame` callback `frame_id`
    /// with `Presented(None)`.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn complete_wayland_frame(
        &mut self,
        frame_id: u64,
        out: &mut Vec<(u64, PresentedOutcome)>,
    ) {
        let mut i = 0;
        while i < self.in_flight.len() {
            if matches!(self.in_flight[i].wait, TrackedWait::WaylandFrame(id) if id == frame_id) {
                if let Some(entry) = self.in_flight.remove(i) {
                    entry.ids.extend_outcomes(PresentedOutcome::Presented(None), out);
                }
            } else {
                i += 1;
            }
        }
    }

    /// Applies a platform drawable outcome for `drawable_seq`.
    ///
    /// `Presented(_)` completes every batch tracking `drawable_seq` immediately. `Discarded`
    /// removes `drawable_seq` from matching batches and keeps them armed while a superseding
    /// drawable sequence remains in flight; once the last tracked sequence is discarded, the batch
    /// completes with [`PresentedOutcome::Discarded`].
    #[cfg_attr(not(any(test, target_os = "macos", target_os = "windows")), allow(dead_code))]
    pub(crate) fn complete_drawable(
        &mut self,
        drawable_seq: u64,
        outcome: PresentedOutcome,
        out: &mut Vec<(u64, PresentedOutcome)>,
    ) {
        let current_gen = self.surface_gen;
        let mut i = 0;
        while i < self.in_flight.len() {
            let matched = matches!(
                &self.in_flight[i].wait,
                TrackedWait::Drawable { seqs, surface_gen }
                    if *surface_gen == current_gen && seqs.contains(&drawable_seq)
            );
            if !matched {
                i += 1;
                continue;
            }
            match outcome {
                PresentedOutcome::Presented(_) => {
                    if let Some(entry) = self.in_flight.remove(i) {
                        entry.ids.extend_outcomes(outcome, out);
                    }
                }
                PresentedOutcome::Discarded => {
                    let empty = if let TrackedWait::Drawable { seqs, .. } = &mut self.in_flight[i].wait {
                        seqs.retain(|s| s != drawable_seq);
                        seqs.is_empty()
                    } else {
                        false
                    };
                    if empty {
                        if let Some(entry) = self.in_flight.remove(i) {
                            entry.ids.extend_outcomes(PresentedOutcome::Discarded, out);
                        }
                    } else {
                        i += 1;
                    }
                }
            }
        }
    }

    /// Appends every currently waiting `Drawable` sequence number to `out` (deduplicated).
    #[cfg(any(test, target_os = "windows"))]
    pub(crate) fn extend_waiting_drawables(&self, out: &mut Vec<u64>) {
        for entry in &self.in_flight {
            if let TrackedWait::Drawable { seqs, surface_gen } = &entry.wait
                && *surface_gen == self.surface_gen
            {
                seqs.for_each(|seq| {
                    if !out.contains(&seq) {
                        out.push(seq);
                    }
                });
            }
        }
    }

    /// Resolves any remaining `Drawable` entries as `Presented(None)` when a platform tracker
    /// reports unsupported statistics or stops waiting after a frame was already submitted.
    #[cfg(any(test, target_os = "windows"))]
    pub(crate) fn resolve_drawables_without_clock(&mut self, out: &mut Vec<(u64, PresentedOutcome)>) {
        let mut i = 0;
        while i < self.in_flight.len() {
            if matches!(self.in_flight[i].wait, TrackedWait::Drawable { .. }) {
                if let Some(entry) = self.in_flight.remove(i) {
                    entry.ids.extend_outcomes(PresentedOutcome::Presented(None), out);
                }
            } else {
                i += 1;
            }
        }
    }

    /// Advances the surface generation when a window's surface is dropped or replaced (GPU
    /// recovery, same-device surface recreation, or swap-chain alpha rebind) and drains every
    /// in-flight batch from the replaced surface with [`PresentedOutcome::Discarded`], ensuring
    /// an old surface's waiters never carry forward onto or receive `Presented` from a
    /// replacement surface.
    pub(crate) fn on_surface_replaced(&mut self, out: &mut Vec<(u64, PresentedOutcome)>) {
        self.surface_gen = self.surface_gen.wrapping_add(1);
        self.discard_all(out);
    }

    /// Drains every in-flight batch with [`PresentedOutcome::Discarded`] (for hide, close,
    /// surface loss, or GPU device loss).
    pub(crate) fn discard_all(&mut self, out: &mut Vec<(u64, PresentedOutcome)>) {
        for entry in self.in_flight.drain(..) {
            entry.ids.extend_outcomes(PresentedOutcome::Discarded, out);
        }
    }

    /// Clears in-flight tracking without emitting completions (used when teardown cancels all
    /// callbacks directly through [`AfterPresentedQueue::take_all_unanswered_ids`]).
    pub(crate) fn clear(&mut self) {
        self.surface_gen = self.surface_gen.wrapping_add(1);
        self.in_flight.clear();
    }
}

#[cfg(test)]
#[path = "after_presented_tests.rs"]
mod tests;