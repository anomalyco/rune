//! Exact [`PresentedFrame`] hit-testing over a bounded `Arc<PresentedFrame>` history ring.
//!
//! Hard invariants enforced here:
//! - Prefer host-confirmed scanout timestamps over unconfirmed predicted submissions, up to a
//!   bounded confirmation lag (`max_confirm_lag_s`) so post-stall clicks do not stay pinned to a
//!   stale pre-stall frame when no discard signal arrived.
//! - Never select an explicitly discarded commit or a future frame (including `frame_hint`).
//! - Never extrapolate discrete `Press`, `Release`, or `Hover` events.
//! - Extrapolate ONLY an already-captured continuous gesture (`CapturedMove`) with non-zero
//!   unpinned motion, clamped to `max_extrapolation_s` (`<= 0.032 s`) and clamped inside
//!   `PopulatedRange` for scroll.
//! - Reject stale or removed target, layer, surface, and device generations.

use std::collections::VecDeque;
use std::sync::Arc;

pub(crate) mod select;

use super::frame::{FrameStatus, FrameTiming, PresentedFrame, TimestampKind};
use super::query::HitTimestampTrust;
use super::types::{
    DEFAULT_MAX_CONFIRM_LAG_S, DeviceGeneration, FrameId, HARD_MAX_EXTRAPOLATION_S,
    MAX_HISTORY_CAPACITY, SurfaceGeneration,
};

static HISTORY_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.present.history");

struct HistoryGauge(procwatch::Lease);

impl Default for HistoryGauge {
    fn default() -> Self {
        Self(procwatch::Lease::empty(&HISTORY_GAUGE))
    }
}

impl core::fmt::Debug for HistoryGauge {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("HistoryGauge")
            .field(&self.0.bytes())
            .finish()
    }
}

impl HistoryGauge {
    #[inline]
    fn set(&mut self, bytes: usize) {
        if procwatch::gauges_enabled() {
            self.0.set(bytes);
        }
    }
}

/// Incremental O(1) mutation mirroring the canonical ring into the native read-side mirror
/// without deep-cloning `PresentedFrame` buffers.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
pub(crate) enum RingDelta {
    Push(Arc<PresentedFrame>),
    Confirm {
        frame_id: FrameId,
        actual_present_s: f64,
    },
    Discard {
        frame_id: FrameId,
    },
    SetTargetPresent {
        frame_id: FrameId,
        target_present_s: f64,
    },
    InvalidateSurface(SurfaceGeneration),
    InvalidateDevice(DeviceGeneration),
    SetCapacity(usize),
    DrainAll,
}

#[derive(Clone, Debug)]
struct RingSlot {
    frame: Arc<PresentedFrame>,
    status: FrameStatus,
    target_present_s: f64,
    confirmed_present_s: Option<f64>,
}

impl RingSlot {
    fn from_arc(frame: Arc<PresentedFrame>) -> Self {
        let status = frame.status;
        let target_present_s = frame.timing.target_present_s;
        let confirmed_present_s = frame.timing.confirmed_present_s;
        Self {
            frame,
            status,
            target_present_s,
            confirmed_present_s,
        }
    }

    #[inline]
    fn display_time_s(&self) -> f64 {
        self.confirmed_present_s.unwrap_or(self.target_present_s)
    }

    #[inline]
    fn is_confirmed(&self) -> bool {
        self.status == FrameStatus::Confirmed
    }

    #[inline]
    fn is_discarded(&self) -> bool {
        self.status == FrameStatus::Discarded
    }

    #[inline]
    fn trust(&self) -> HitTimestampTrust {
        if self.is_confirmed() {
            HitTimestampTrust::Confirmed
        } else {
            HitTimestampTrust::Predicted
        }
    }

    #[inline]
    fn timing(&self) -> FrameTiming {
        FrameTiming {
            sample_time_s: self.frame.timing.sample_time_s,
            target_present_s: self.target_present_s,
            confirmed_present_s: self.confirmed_present_s,
            kind: if self.is_confirmed() {
                TimestampKind::Confirmed
            } else {
                TimestampKind::Predicted
            },
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn materialize(&self) -> PresentedFrame {
        let mut out = (*self.frame).clone();
        out.status = self.status;
        out.timing = self.timing();
        out
    }
}

/// Bounded FIFO ring buffer of recent `Arc<PresentedFrame>` snapshots for exact hit-testing.
///
/// Status/timing updates (`confirm`, `discard`, `set_target_present`) mutate compact inline
/// slot metadata with zero frame cloning.
#[derive(Debug)]
pub struct PresentedFrameRing {
    slots: VecDeque<RingSlot>,
    capacity: usize,
    evicted_any: bool,
    evictions: u64,
    current_surface_gen: SurfaceGeneration,
    current_device_gen: DeviceGeneration,
    max_extrapolation_s: f64,
    max_confirm_lag_s: f64,
    /// `true` on the canonical ring (counts shared `Arc<PresentedFrame>` payloads once);
    /// `false` on the threaded read mirror (counts only its own `VecDeque<RingSlot>` table).
    count_shared_frames: bool,
    gauge: HistoryGauge,
}

impl PresentedFrameRing {
    pub fn new(
        capacity: usize,
        max_extrapolation_s: f64,
        max_confirm_lag_s: f64,
        count_shared_frames: bool,
    ) -> Self {
        let cap = capacity.clamp(1, MAX_HISTORY_CAPACITY);
        let max_extrap = if max_extrapolation_s.is_finite() {
            max_extrapolation_s.clamp(0.0, HARD_MAX_EXTRAPOLATION_S)
        } else {
            0.0
        };
        let max_lag = if max_confirm_lag_s.is_finite() {
            max_confirm_lag_s.clamp(0.0, 5.0)
        } else {
            DEFAULT_MAX_CONFIRM_LAG_S
        };
        Self {
            slots: VecDeque::with_capacity(cap),
            capacity: cap,
            evicted_any: false,
            evictions: 0,
            current_surface_gen: SurfaceGeneration(0),
            current_device_gen: DeviceGeneration(0),
            max_extrapolation_s: max_extrap,
            max_confirm_lag_s: max_lag,
            count_shared_frames,
            gauge: HistoryGauge::default(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Total number of occupied slots evicted when pushing a new frame at capacity.
    #[inline]
    pub fn evictions(&self) -> u64 {
        self.evictions
    }

    #[inline]
    pub fn latest(&self) -> Option<&Arc<PresentedFrame>> {
        self.slots.back().map(|s| &s.frame)
    }

    /// Newest retained slot for `frame_id`.
    fn slot(&self, frame_id: FrameId) -> Option<&RingSlot> {
        self.slots
            .iter()
            .rev()
            .find(|s| s.frame.frame_id == frame_id)
    }

    /// Newest retained slot for `frame_id` while it is still [`FrameStatus::Submitted`].
    fn submitted_slot_mut(&mut self, frame_id: FrameId) -> Option<&mut RingSlot> {
        let slot = self
            .slots
            .iter_mut()
            .rev()
            .find(|s| s.frame.frame_id == frame_id)?;
        (slot.status == FrameStatus::Submitted).then_some(slot)
    }

    pub fn get(&self, frame_id: FrameId) -> Option<&Arc<PresentedFrame>> {
        self.slot(frame_id).map(|s| &s.frame)
    }

    pub fn status_of(&self, frame_id: FrameId) -> Option<FrameStatus> {
        self.slot(frame_id).map(|s| s.status)
    }

    pub fn timing_of(&self, frame_id: FrameId) -> Option<FrameTiming> {
        self.slot(frame_id).map(RingSlot::timing)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn materialize_all(&self) -> Vec<PresentedFrame> {
        self.slots.iter().map(RingSlot::materialize).collect()
    }

    /// Selects the lowest-priority slot index to evict: oldest `Discarded` first, then oldest
    /// `Submitted`, then oldest `Confirmed` strictly older than the newest `Confirmed` slot.
    /// Returns `None` only when the ring's sole slot is the newest `Confirmed` frame.
    fn pick_eviction_index(&self) -> Option<usize> {
        let newest_confirmed = self.slots.iter().rposition(RingSlot::is_confirmed);
        self.slots
            .iter()
            .position(RingSlot::is_discarded)
            .or_else(|| self.slots.iter().position(|s| s.status == FrameStatus::Submitted))
            .or_else(|| {
                self.slots
                    .iter()
                    .enumerate()
                    .position(|(i, s)| s.is_confirmed() && Some(i) != newest_confirmed)
            })
    }

    /// Updates the ring capacity (clamped to `1..=MAX_HISTORY_CAPACITY`), evicting lowest-priority
    /// slots if shrinking without evicting the newest `Confirmed` slot.
    pub fn set_capacity(&mut self, capacity: usize) {
        let cap = capacity.clamp(1, MAX_HISTORY_CAPACITY);
        if cap == self.capacity {
            return;
        }
        self.capacity = cap;
        while self.slots.len() > self.capacity {
            let Some(victim) = self.pick_eviction_index() else {
                break;
            };
            self.evicted_any = true;
            if self.slots.remove(victim).is_some() {
                self.evictions = self.evictions.saturating_add(1);
            }
        }
        if self.slots.capacity() < self.capacity {
            self.slots.reserve(self.capacity - self.slots.len());
        }
        self.update_gauge();
    }

    /// Pushes a newly submitted frame, evicting `Discarded` before `Submitted`/`Confirmed` when at
    /// capacity and never evicting the newest `Confirmed` slot.
    pub fn push(&mut self, frame: Arc<PresentedFrame>) -> Option<Arc<PresentedFrame>> {
        self.current_surface_gen = self.current_surface_gen.max(frame.surface_gen);
        self.current_device_gen = self.current_device_gen.max(frame.device_gen);
        let evicted = if self.slots.len() >= self.capacity {
            let victim = match self.pick_eviction_index() {
                Some(idx) => Some(idx),
                None if frame.status == FrameStatus::Confirmed && !self.slots.is_empty() => Some(0),
                None => {
                    // Never evict the sole newest Confirmed slot for an unconfirmed/discarded frame.
                    self.evicted_any = true;
                    self.evictions = self.evictions.saturating_add(1);
                    return Some(frame);
                }
            };
            self.evicted_any = true;
            let popped = victim.and_then(|idx| self.slots.remove(idx)).map(|s| s.frame);
            if popped.is_some() {
                self.evictions = self.evictions.saturating_add(1);
            }
            popped
        } else {
            None
        };
        self.slots.push_back(RingSlot::from_arc(frame));
        self.update_gauge();
        evicted
    }

    /// Updates the predicted scanout deadline of an unconfirmed submitted frame (for example from
    /// `FrameEncoded::presents_at()`).
    pub fn set_target_present(&mut self, frame_id: FrameId, target_present_s: f64) -> bool {
        if !target_present_s.is_finite() {
            return false;
        }
        let Some(slot) = self.submitted_slot_mut(frame_id) else {
            return false;
        };
        slot.target_present_s = target_present_s;
        true
    }

    /// Upgrades an unconfirmed submitted frame to [`FrameStatus::Confirmed`] using actual scanout
    /// feedback. First confirmation wins so re-presenting an unchanged settled frame never
    /// overwrites its original scanout timestamp or double-counts confirmed frames.
    pub fn confirm(&mut self, frame_id: FrameId, actual_present_s: f64) -> bool {
        if !actual_present_s.is_finite() {
            return false;
        }
        let Some(slot) = self.submitted_slot_mut(frame_id) else {
            return false;
        };
        slot.status = FrameStatus::Confirmed;
        slot.confirmed_present_s = Some(actual_present_s);
        true
    }

    /// Marks an unconfirmed submitted frame as [`FrameStatus::Discarded`] so it is never hit.
    pub fn discard(&mut self, frame_id: FrameId) -> bool {
        let Some(slot) = self.submitted_slot_mut(frame_id) else {
            return false;
        };
        slot.status = FrameStatus::Discarded;
        true
    }

    /// Updates active surface generation and drops stale-surface frames from the ring.
    pub fn invalidate_surface(&mut self, surface_gen: SurfaceGeneration) {
        self.current_surface_gen = self.current_surface_gen.max(surface_gen);
        let target = self.current_surface_gen;
        self.slots.retain(|slot| slot.frame.surface_gen == target);
        self.update_gauge();
    }

    /// Updates active device generation and drops stale-device frames from the ring.
    pub fn invalidate_device(&mut self, device_gen: DeviceGeneration) {
        self.current_device_gen = self.current_device_gen.max(device_gen);
        let target = self.current_device_gen;
        self.slots.retain(|slot| slot.frame.device_gen == target);
        self.update_gauge();
    }

    /// Clears all retained history entries.
    pub fn clear(&mut self) {
        self.slots.clear();
        self.update_gauge();
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn apply_delta(&mut self, delta: RingDelta) {
        match delta {
            RingDelta::Push(frame) => {
                let _ = self.push(frame);
            }
            RingDelta::Confirm {
                frame_id,
                actual_present_s,
            } => {
                let _ = self.confirm(frame_id, actual_present_s);
            }
            RingDelta::Discard { frame_id } => {
                let _ = self.discard(frame_id);
            }
            RingDelta::SetTargetPresent {
                frame_id,
                target_present_s,
            } => {
                let _ = self.set_target_present(frame_id, target_present_s);
            }
            RingDelta::InvalidateSurface(surface_gen) => {
                self.invalidate_surface(surface_gen);
            }
            RingDelta::InvalidateDevice(device_gen) => {
                self.invalidate_device(device_gen);
            }
            RingDelta::SetCapacity(cap) => {
                self.set_capacity(cap);
            }
            RingDelta::DrainAll => {
                self.clear();
            }
        }
    }

    pub fn approx_heap_bytes(&self) -> usize {
        let table = self.slots.capacity() * core::mem::size_of::<RingSlot>();
        if !self.count_shared_frames {
            return table;
        }
        let shared: usize = self
            .slots
            .iter()
            .map(|s| core::mem::size_of::<PresentedFrame>() + s.frame.approx_heap_bytes())
            .sum();
        table + shared
    }

    fn update_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let bytes = self.approx_heap_bytes();
            self.gauge.set(bytes);
        }
    }
}
