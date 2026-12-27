//! Shared per-swapchain `VK_GOOGLE_display_timing` coordinator for [`super::super::AndroidSurface`].
//!
//! Multiple stacked Android pages draw onto one shared Vulkan swapchain. Keeping a single
//! [`DisplayTimingTracker`] at the surface level ensures:
//! - `presentID` tags are monotonically unique across all pages (zero cross-page collision).
//! - Draining `vkGetPastPresentationTimingGOOGLE` routes each resolved `CompletedPresentTime` and
//!   `TouchPresentTiming` strictly back to its owning page's [`ObservationSlot`] (checked against
//!   that page's live `FrameGate` `(enabled, epoch)`), never to whichever page happened to draw
//!   most recently.
//! - Closing a page discards only that page's unresolved touch-tracked frames, while swapchain
//!   generation changes, detach, or surface drop discard and route all owners' unresolved entries.

use std::cell::RefCell;
use std::rc::Rc;

use rune_gpu::PastPresentationTiming;

use crate::frame::present_time::DisplayTimingTracker;
use crate::frame::present_time::display_timing::MAX_PENDING_PRESENTS;
use crate::frame::stage::{
    CompletedPresentTime, ObservationSlot, PendingTouchPresent, PresentMarginTiming,
    ResolvedTouchPresent,
};
use crate::time::Instant;

const PENDING_CAP: usize = 64;
const FLUSH_OWNER_CAP: usize = PENDING_CAP + MAX_PENDING_PRESENTS;

type TaggedPresent = (u64, CompletedPresentTime, PresentMarginTiming);
type ReadyPresent = Option<(ObservationSlot, u64, CompletedPresentTime, PresentMarginTiming)>;
type ReadyTouch = Option<(ObservationSlot, ResolvedTouchPresent)>;

/// UI-thread shared handle to a surface's [`SharedDisplayTiming`] coordinator.
pub(crate) type SharedDisplayTimingHandle = Rc<RefCell<SharedDisplayTiming>>;

/// Coordinates `VK_GOOGLE_display_timing` correlation and owner-routed delivery for all pages
/// sharing one Android Vulkan swapchain.
pub(crate) struct SharedDisplayTiming {
    last_swap_gen: Option<u64>,
    tracker: DisplayTimingTracker,
    owners: Vec<(u64, ObservationSlot)>,
    pending_present: [Option<(u64, TaggedPresent)>; PENDING_CAP],
    pending_present_len: usize,
    pending_touch: [Option<(u64, ResolvedTouchPresent)>; PENDING_CAP],
    pending_touch_len: usize,
    #[cfg(target_os = "android")]
    timing_scratch: Vec<PastPresentationTiming>,
}

fn push_ring<T: Copy, const N: usize>(buf: &mut [Option<T>; N], len: &mut usize, item: T) {
    if *len < N {
        buf[*len] = Some(item);
        *len += 1;
    } else {
        buf.rotate_left(1);
        buf[N - 1] = Some(item);
    }
}

fn compact_without_owner<T: Copy, const N: usize>(
    buf: &mut [Option<(u64, T)>; N],
    len: &mut usize,
    owner_id: u64,
    mut on_removed: impl FnMut(T),
) {
    let mut write = 0usize;
    let count = *len;
    for read in 0..count {
        if let Some((owner, item)) = buf[read].take() {
            if owner == owner_id {
                on_removed(item);
            } else {
                buf[write] = Some((owner, item));
                write += 1;
            }
        }
    }
    *len = write;
}

impl SharedDisplayTiming {
    pub(crate) const fn new() -> Self {
        Self {
            last_swap_gen: None,
            tracker: DisplayTimingTracker::new(),
            owners: Vec::new(),
            pending_present: [None; PENDING_CAP],
            pending_present_len: 0,
            pending_touch: [None; PENDING_CAP],
            pending_touch_len: 0,
            #[cfg(target_os = "android")]
            timing_scratch: Vec::new(),
        }
    }

    pub(crate) fn new_handle() -> SharedDisplayTimingHandle {
        Rc::new(RefCell::new(Self::new()))
    }

    #[inline]
    pub(crate) fn has_tracker_pending(&self) -> bool {
        self.tracker.has_pending()
    }

    #[inline]
    pub(crate) fn has_pending(&self) -> bool {
        self.tracker.has_pending() || self.has_ready()
    }

    #[inline]
    fn has_ready(&self) -> bool {
        self.pending_present_len > 0 || self.pending_touch_len > 0
    }

    fn ensure_owner(
        &mut self,
        owner_id: u64,
        get_slot: impl FnOnce() -> Option<ObservationSlot>,
    ) -> bool {
        if self.owners.iter().any(|(id, _)| *id == owner_id) {
            return true;
        }
        let Some(slot) = get_slot() else {
            return false;
        };
        self.owners.push((owner_id, slot));
        true
    }

    fn slot_for(&self, owner_id: u64) -> Option<ObservationSlot> {
        self.owners
            .iter()
            .find(|(id, _)| *id == owner_id)
            .map(|(_, slot)| slot.clone())
    }

    fn prune_owners(&mut self) {
        let tracker = &self.tracker;
        let presents = &self.pending_present[..self.pending_present_len];
        let touches = &self.pending_touch[..self.pending_touch_len];
        self.owners.retain(|(owner_id, _)| {
            tracker.has_pending_for_owner(*owner_id)
                || presents
                    .iter()
                    .any(|e| e.is_some_and(|(o, _)| o == *owner_id))
                || touches
                    .iter()
                    .any(|e| e.is_some_and(|(o, _)| o == *owner_id))
        });
    }

    /// Moves all unresolved touch-tracked entries across all owners into `pending_touch` as
    /// `Discarded`, drops staged `CompletedPresentTime` entries, and resets swapchain cadence.
    /// Registered `owners` remain until `deliver_all` / `flush_discarded_all` drains them.
    pub(crate) fn discard_all(&mut self) {
        self.last_swap_gen = None;
        let mut buf: [Option<(u64, ResolvedTouchPresent)>; MAX_PENDING_PRESENTS] =
            [None; MAX_PENDING_PRESENTS];
        let mut len = 0usize;
        self.tracker.drain_discarded_and_clear(|owner, item| {
            if len < MAX_PENDING_PRESENTS {
                buf[len] = Some((owner, item));
                len += 1;
            }
        });
        self.pending_present = [None; PENDING_CAP];
        self.pending_present_len = 0;
        for entry in buf[..len].iter().copied().flatten() {
            push_ring(&mut self.pending_touch, &mut self.pending_touch_len, entry);
        }
        self.prune_owners();
    }

    fn sync_swapchain_gen(&mut self, swap_gen: u64) {
        if self.last_swap_gen != Some(swap_gen) {
            self.discard_all();
            self.last_swap_gen = Some(swap_gen);
        }
    }

    /// Silently drops pending and buffered entries belonging solely to `owner_id` (used when that
    /// page's `FrameGate` turns off), leaving sibling pages untouched.
    pub(crate) fn clear_owner(&mut self, owner_id: u64) {
        self.tracker.drain_discarded_for_owner(owner_id, |_| {});
        compact_without_owner(
            &mut self.pending_present,
            &mut self.pending_present_len,
            owner_id,
            |_| {},
        );
        compact_without_owner(
            &mut self.pending_touch,
            &mut self.pending_touch_len,
            owner_id,
            |_| {},
        );
        self.prune_owners();
    }

    #[cfg(target_os = "android")]
    pub(crate) fn harvest(&mut self, surface: &rune_gpu::Surface<'_>, swap_gen: u64) {
        if !surface.supports_display_timing() {
            return;
        }
        self.sync_swapchain_gen(swap_gen);
        if self.tracker.refresh_duration_ns().is_none() {
            self.tracker
                .set_refresh_duration_ns(surface.refresh_cycle_duration_ns());
        }
        let mut scratch = std::mem::take(&mut self.timing_scratch);
        scratch.clear();
        surface.take_past_presentation_timings(&mut scratch);
        if !scratch.is_empty() {
            self.ingest(&scratch, super::monotonic_now_ns());
        }
        self.timing_scratch = scratch;
    }

    #[cfg(target_os = "android")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn arm(
        &mut self,
        surface: &rune_gpu::Surface<'_>,
        swap_gen: u64,
        owner_id: u64,
        gate_epoch: u64,
        get_slot: impl FnOnce() -> Option<ObservationSlot>,
        frame_seq: u64,
        target: Option<Instant>,
    ) -> Option<u32> {
        if !surface.supports_display_timing() {
            return None;
        }
        self.harvest(surface, swap_gen);
        let id = self.record_present_submitted(
            swap_gen,
            owner_id,
            gate_epoch,
            get_slot,
            frame_seq,
            target,
            crate::time::now(),
            super::monotonic_now_ns(),
        )?;
        surface.set_next_present_id(id);
        Some(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_present_submitted(
        &mut self,
        swap_gen: u64,
        owner_id: u64,
        gate_epoch: u64,
        get_slot: impl FnOnce() -> Option<ObservationSlot>,
        frame_seq: u64,
        target: Option<Instant>,
        now: Instant,
        now_ns: u64,
    ) -> Option<u32> {
        self.sync_swapchain_gen(swap_gen);
        if !self.ensure_owner(owner_id, get_slot) {
            return None;
        }
        let (id, evicted) = self
            .tracker
            .alloc_and_record(owner_id, gate_epoch, frame_seq, target, now, now_ns);
        if let Some(evicted) = evicted {
            push_ring(
                &mut self.pending_touch,
                &mut self.pending_touch_len,
                evicted,
            );
        }
        Some(id)
    }

    pub(crate) fn attach_touch(
        &mut self,
        owner_id: u64,
        present_id: u32,
        touch: PendingTouchPresent,
    ) -> bool {
        self.tracker.attach_touch(owner_id, present_id, touch)
    }

    pub(crate) fn ingest(&mut self, samples: &[PastPresentationTiming], now_ns: u64) {
        let mut buf: [Option<(u64, TaggedPresent)>; PENDING_CAP] = [None; PENDING_CAP];
        let mut len = 0usize;
        let mut touch_buf: [Option<(u64, ResolvedTouchPresent)>; MAX_PENDING_PRESENTS] =
            [None; MAX_PENDING_PRESENTS];
        let mut touch_len = 0usize;
        self.tracker.ingest_with_margin(
            samples,
            now_ns,
            |owner, gate_epoch, sample, margin| {
                push_ring(&mut buf, &mut len, (owner, (gate_epoch, sample, margin)));
            },
            |owner, touch| push_ring(&mut touch_buf, &mut touch_len, (owner, touch)),
        );
        for entry in buf[..len].iter().copied().flatten() {
            push_ring(
                &mut self.pending_present,
                &mut self.pending_present_len,
                entry,
            );
        }
        for entry in touch_buf[..touch_len].iter().copied().flatten() {
            push_ring(&mut self.pending_touch, &mut self.pending_touch_len, entry);
        }
    }

    /// Delivers all buffered `CompletedPresentTime` and `TouchPresentTiming` records strictly to
    /// their owning [`ObservationSlot`]s outside any `RefCell` borrow, checking each owner's live
    /// `FrameGate` state (`(true, gate_epoch)`).
    ///
    /// If `defer == Some((owner_id, seq, gate_epoch))` matches an entry whose live gate is still
    /// enabled at `gate_epoch`, that entry is returned instead of delivered so the caller can emit
    /// it immediately after `FrameObservation::Encoded(seq)`.
    pub(crate) fn deliver_all(
        handle: &SharedDisplayTimingHandle,
        defer: Option<(u64, u64, u64)>,
    ) -> Option<ResolvedTouchPresent> {
        let mut presents: [ReadyPresent; PENDING_CAP] = [const { None }; PENDING_CAP];
        let mut plen = 0usize;
        let mut touches: [ReadyTouch; PENDING_CAP] = [const { None }; PENDING_CAP];
        let mut tlen = 0usize;
        {
            let mut guard = handle.borrow_mut();
            let state = &mut *guard;
            if !state.has_ready() {
                state.prune_owners();
                return None;
            }
            let pcount = state.pending_present_len;
            state.pending_present_len = 0;
            for i in 0..pcount {
                if let Some((owner, (gate_epoch, pt, margin))) = state.pending_present[i].take()
                    && let Some(slot) = state.slot_for(owner)
                {
                    presents[plen] = Some((slot, gate_epoch, pt, margin));
                    plen += 1;
                }
            }
            let tcount = state.pending_touch_len;
            state.pending_touch_len = 0;
            for i in 0..tcount {
                if let Some((owner, resolved)) = state.pending_touch[i].take()
                    && let Some(slot) = state.slot_for(owner)
                {
                    touches[tlen] = Some((slot, resolved));
                    tlen += 1;
                }
            }
            state.prune_owners();
        }
        for (slot, gate_epoch, pt, margin) in presents[..plen].iter_mut().filter_map(Option::take) {
            slot.deliver_presented_time_for_epoch(gate_epoch, pt);
            slot.deliver_present_margin_for_epoch(gate_epoch, &margin);
        }
        let mut deferred = None;
        for (slot, resolved) in touches[..tlen].iter_mut().filter_map(Option::take) {
            if defer == Some((slot.observer_id(), resolved.timing.seq, resolved.gate_epoch)) {
                if slot.gate().state() == (true, resolved.gate_epoch) {
                    deferred = Some(resolved);
                }
            } else {
                slot.deliver_touch_presented_for_epoch(resolved.gate_epoch, &resolved.timing);
            }
        }
        deferred
    }
}

/// Discards and delivers all unresolved/buffered touch-tracked frames belonging solely to
/// `owner_id` (checked against its live `FrameGate` epoch), leaving sibling pages untouched.
pub(crate) fn flush_discarded_for_owner(handle: &SharedDisplayTimingHandle, owner_id: u64) {
    let mut out: [Option<ResolvedTouchPresent>; FLUSH_OWNER_CAP] = [None; FLUSH_OWNER_CAP];
    let mut len = 0usize;
    let slot = {
        let mut guard = handle.borrow_mut();
        let state = &mut *guard;
        let slot = state.slot_for(owner_id);
        compact_without_owner(
            &mut state.pending_present,
            &mut state.pending_present_len,
            owner_id,
            |_| {},
        );
        compact_without_owner(
            &mut state.pending_touch,
            &mut state.pending_touch_len,
            owner_id,
            |item| push_ring(&mut out, &mut len, item),
        );
        state
            .tracker
            .drain_discarded_for_owner(owner_id, |item| push_ring(&mut out, &mut len, item));
        state.prune_owners();
        slot
    };
    if !std::thread::panicking()
        && let Some(slot) = slot
    {
        for resolved in out[..len].iter().copied().flatten() {
            slot.deliver_touch_presented_for_epoch(resolved.gate_epoch, &resolved.timing);
        }
    }
}

/// Discards all unresolved touch-tracked frames across every owner on the shared swapchain (e.g.
/// on surface detach, reattach, or drop) and routes each `Discarded` record to its owning page if
/// its live `FrameGate` epoch still matches.
pub(crate) fn flush_shared_display_timing(slot: &Option<SharedDisplayTimingHandle>) {
    let Some(handle) = slot else {
        return;
    };
    {
        let mut state = handle.borrow_mut();
        if !state.has_pending() {
            state.prune_owners();
            return;
        }
        state.discard_all();
    }
    if !std::thread::panicking() {
        let _ = SharedDisplayTiming::deliver_all(handle, None);
    } else {
        let mut guard = handle.borrow_mut();
        let state = &mut *guard;
        state.pending_touch = [None; PENDING_CAP];
        state.pending_touch_len = 0;
        state.owners.clear();
    }
}
