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

use rune_motion::Vec2;

use super::frame::{FrameStatus, FrameTiming, PresentedFrame, TimestampKind};
use super::query::{
    CapturedGesture, HitOutcome, HitQuery, HitRejectReason, HitResult, HitStalenessPolicy,
    HitTimestampTrust, PointerQueryKind,
};
use super::registry::TargetRegistry;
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

    #[inline]
    pub fn latest(&self) -> Option<&Arc<PresentedFrame>> {
        self.slots.back().map(|s| &s.frame)
    }

    pub fn get(&self, frame_id: FrameId) -> Option<&Arc<PresentedFrame>> {
        self.slots
            .iter()
            .rev()
            .find(|s| s.frame.frame_id == frame_id)
            .map(|s| &s.frame)
    }

    pub fn status_of(&self, frame_id: FrameId) -> Option<FrameStatus> {
        self.slots
            .iter()
            .rev()
            .find(|s| s.frame.frame_id == frame_id)
            .map(|s| s.status)
    }

    pub fn timing_of(&self, frame_id: FrameId) -> Option<FrameTiming> {
        self.slots
            .iter()
            .rev()
            .find(|s| s.frame.frame_id == frame_id)
            .map(RingSlot::timing)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn materialize_all(&self) -> Vec<PresentedFrame> {
        self.slots.iter().map(RingSlot::materialize).collect()
    }

    /// Pushes a newly submitted frame, evicting the oldest entry if at capacity.
    pub fn push(&mut self, frame: Arc<PresentedFrame>) -> Option<Arc<PresentedFrame>> {
        if frame.surface_gen > self.current_surface_gen {
            self.current_surface_gen = frame.surface_gen;
        }
        if frame.device_gen > self.current_device_gen {
            self.current_device_gen = frame.device_gen;
        }
        let evicted = if self.slots.len() >= self.capacity {
            self.evicted_any = true;
            self.slots.pop_front().map(|s| s.frame)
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
        for slot in self.slots.iter_mut().rev() {
            if slot.frame.frame_id == frame_id {
                if slot.status == FrameStatus::Submitted {
                    slot.target_present_s = target_present_s;
                    return true;
                }
                return false;
            }
        }
        false
    }

    /// Upgrades an unconfirmed submitted frame to [`FrameStatus::Confirmed`] using actual scanout
    /// feedback. First confirmation wins so re-presenting an unchanged settled frame never
    /// overwrites its original scanout timestamp or double-counts confirmed frames.
    pub fn confirm(&mut self, frame_id: FrameId, actual_present_s: f64) -> bool {
        if !actual_present_s.is_finite() {
            return false;
        }
        for slot in self.slots.iter_mut().rev() {
            if slot.frame.frame_id == frame_id {
                if slot.status != FrameStatus::Submitted {
                    return false;
                }
                slot.status = FrameStatus::Confirmed;
                slot.confirmed_present_s = Some(actual_present_s);
                return true;
            }
        }
        false
    }

    /// Marks an unconfirmed submitted frame as [`FrameStatus::Discarded`] so it is never hit.
    pub fn discard(&mut self, frame_id: FrameId) -> bool {
        for slot in self.slots.iter_mut().rev() {
            if slot.frame.frame_id == frame_id {
                if slot.status == FrameStatus::Submitted {
                    slot.status = FrameStatus::Discarded;
                    return true;
                }
                return false;
            }
        }
        false
    }

    /// Updates active surface generation and drops stale-surface frames from the ring.
    pub fn invalidate_surface(&mut self, surface_gen: SurfaceGeneration) {
        if surface_gen > self.current_surface_gen {
            self.current_surface_gen = surface_gen;
        }
        let target = self.current_surface_gen;
        self.slots.retain(|slot| slot.frame.surface_gen == target);
        self.update_gauge();
    }

    /// Updates active device generation and drops stale-device frames from the ring.
    pub fn invalidate_device(&mut self, device_gen: DeviceGeneration) {
        if device_gen > self.current_device_gen {
            self.current_device_gen = device_gen;
        }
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
            RingDelta::DrainAll => {
                self.clear();
            }
        }
    }

    /// Resolves `query` against the frame actually shown to the user at `query.event_time_s`.
    /// Selects the exact eligible [`PresentedFrame`] and timestamp trust for `query` using the
    /// same rules as [`Self::hit_test`], without running target iteration.
    pub(crate) fn select_frame_for_query(
        &self,
        query: &HitQuery,
    ) -> Result<(Arc<PresentedFrame>, HitTimestampTrust), HitRejectReason> {
        if !query.point.x.is_finite()
            || !query.point.y.is_finite()
            || !query.event_time_s.is_finite()
        {
            return Err(HitRejectReason::InvalidInput);
        }
        if let Some(expected) = query.expected_device_gen
            && expected != self.current_device_gen
        {
            return Err(HitRejectReason::StaleDeviceGeneration {
                expected,
                actual: self.current_device_gen,
            });
        }
        if let Some(expected) = query.expected_surface_gen
            && expected != self.current_surface_gen
        {
            return Err(HitRejectReason::StaleSurfaceGeneration {
                expected,
                actual: self.current_surface_gen,
            });
        }
        let slot = self.select_slot(query)?;
        let trust = if slot.is_confirmed() {
            HitTimestampTrust::Confirmed
        } else {
            HitTimestampTrust::Predicted
        };
        Ok((Arc::clone(&slot.frame), trust))
    }

    pub fn hit_test(&self, query: &HitQuery, targets: &TargetRegistry) -> HitOutcome {
        if !query.point.x.is_finite()
            || !query.point.y.is_finite()
            || !query.event_time_s.is_finite()
        {
            return HitOutcome::Rejected(HitRejectReason::InvalidInput);
        }
        if let Some(expected) = query.expected_device_gen
            && expected != self.current_device_gen
        {
            return HitOutcome::Rejected(HitRejectReason::StaleDeviceGeneration {
                expected,
                actual: self.current_device_gen,
            });
        }
        if let Some(expected) = query.expected_surface_gen
            && expected != self.current_surface_gen
        {
            return HitOutcome::Rejected(HitRejectReason::StaleSurfaceGeneration {
                expected,
                actual: self.current_surface_gen,
            });
        }
        if query.staleness == HitStalenessPolicy::RejectStaleTargets {
            if let Some((target, expected)) = query.expected_target
                && let Err(reason) = targets.check_target(target, expected)
            {
                return HitOutcome::Rejected(reason);
            }
            if let PointerQueryKind::CapturedMove { capture } = query.kind {
                if let Err(reason) = targets.check_layer(capture.layer, capture.layer_generation) {
                    return HitOutcome::Rejected(reason);
                }
                if let Err(reason) = targets.check_target(capture.target, capture.target_generation)
                {
                    return HitOutcome::Rejected(reason);
                }
            }
        }

        let slot = match self.select_slot(query) {
            Ok(s) => s,
            Err(reason) => return HitOutcome::Rejected(reason),
        };

        if let PointerQueryKind::CapturedMove { capture } = query.kind {
            return self.resolve_captured_move(slot, query, capture);
        }

        let frame = &slot.frame;
        let trust = if slot.is_confirmed() {
            HitTimestampTrust::Confirmed
        } else {
            HitTimestampTrust::Predicted
        };

        for entry in &frame.hit_order {
            if !entry.clipped_rect.contains(query.point) {
                continue;
            }
            if query.staleness == HitStalenessPolicy::RejectStaleTargets {
                if let Err(reason) = targets.check_layer(entry.layer, entry.layer_generation) {
                    return HitOutcome::Rejected(reason);
                }
                if let Err(reason) = targets.check_target(entry.target, entry.target_generation) {
                    return HitOutcome::Rejected(reason);
                }
            }
            return HitOutcome::Hit(HitResult {
                target: entry.target,
                target_generation: entry.target_generation,
                layer: entry.layer,
                layer_generation: entry.layer_generation,
                frame_id: frame.frame_id,
                scene_gen: frame.scene_gen,
                surface_gen: frame.surface_gen,
                device_gen: frame.device_gen,
                dpi_scale: frame.dpi_scale,
                window_point: query.point,
                local_point: Vec2::new(
                    query.point.x - entry.local_origin.x,
                    query.point.y - entry.local_origin.y,
                ),
                trust,
            });
        }

        HitOutcome::Miss {
            frame_id: frame.frame_id,
            trust,
        }
    }

    fn resolve_captured_move(
        &self,
        slot: &RingSlot,
        query: &HitQuery,
        capture: CapturedGesture,
    ) -> HitOutcome {
        let frame = &slot.frame;
        let base_confirmed = slot.is_confirmed();
        let base_trust = if base_confirmed {
            HitTimestampTrust::Confirmed
        } else {
            HitTimestampTrust::Predicted
        };

        let base_origin = if let Some(entry) = frame
            .hit_order
            .iter()
            .find(|e| e.layer == capture.layer && e.target == capture.target)
        {
            if entry.layer_generation != capture.layer_generation {
                return HitOutcome::Rejected(HitRejectReason::StaleLayerGeneration {
                    layer: capture.layer,
                    expected: capture.layer_generation,
                    current: entry.layer_generation,
                });
            }
            if entry.target_generation != capture.target_generation {
                return HitOutcome::Rejected(HitRejectReason::StaleTargetGeneration {
                    target: capture.target,
                    expected: capture.target_generation,
                    current: entry.target_generation,
                });
            }
            entry.local_origin
        } else if let Some(local_rect) = query.captured_local_rect
            && let Some(ls) = frame.layer(capture.layer)
        {
            if ls.generation != capture.layer_generation {
                return HitOutcome::Rejected(HitRejectReason::StaleLayerGeneration {
                    layer: capture.layer,
                    expected: capture.layer_generation,
                    current: ls.generation,
                });
            }
            Vec2::new(
                ls.screen_bounds.x - ls.snapped_scroll_offset.x + local_rect.x,
                ls.screen_bounds.y - ls.snapped_scroll_offset.y + local_rect.y,
            )
        } else {
            return HitOutcome::Miss {
                frame_id: frame.frame_id,
                trust: base_trust,
            };
        };

        let raw_dt = (query.event_time_s - slot.display_time_s()).max(0.0);
        let clamped_dt = raw_dt.min(self.max_extrapolation_s);
        let mut extrapolated_origin = base_origin;
        let mut extrapolated_motion = false;

        if clamped_dt > 0.0
            && let Some(ls) = frame.layer(capture.layer)
            && !ls.pinned_for_composition
        {
            let dt = clamped_dt as f32;
            let trans_dx = ls.translation_velocity.x * dt;
            let trans_dy = ls.translation_velocity.y * dt;
            let (scroll_dx, scroll_dy) = if let Some(pop) = ls.populated_scroll {
                let raw_scroll = Vec2::new(
                    ls.scroll_offset.x + ls.scroll_velocity.x * dt,
                    ls.scroll_offset.y + ls.scroll_velocity.y * dt,
                );
                let (clamped_scroll, _) = pop.clamp_offset(raw_scroll, ls.local_bounds.size());
                (
                    clamped_scroll.x - ls.scroll_offset.x,
                    clamped_scroll.y - ls.scroll_offset.y,
                )
            } else {
                (0.0, 0.0)
            };
            if trans_dx != 0.0 || trans_dy != 0.0 || scroll_dx != 0.0 || scroll_dy != 0.0 {
                extrapolated_motion = true;
                extrapolated_origin = Vec2::new(
                    base_origin.x + trans_dx - scroll_dx,
                    base_origin.y + trans_dy - scroll_dy,
                );
            }
        }

        let trust = if extrapolated_motion {
            HitTimestampTrust::Extrapolated {
                clamped_dt_s: clamped_dt,
                was_clamped: raw_dt > self.max_extrapolation_s,
                base_confirmed,
            }
        } else {
            base_trust
        };

        HitOutcome::Hit(HitResult {
            target: capture.target,
            target_generation: capture.target_generation,
            layer: capture.layer,
            layer_generation: capture.layer_generation,
            frame_id: frame.frame_id,
            scene_gen: frame.scene_gen,
            surface_gen: frame.surface_gen,
            device_gen: frame.device_gen,
            dpi_scale: frame.dpi_scale,
            window_point: query.point,
            local_point: Vec2::new(
                query.point.x - extrapolated_origin.x,
                query.point.y - extrapolated_origin.y,
            ),
            trust,
        })
    }

    fn select_slot(&self, query: &HitQuery) -> Result<&RingSlot, HitRejectReason> {
        if let Some(frame_id) = query.frame_hint {
            let Some(slot) = self
                .slots
                .iter()
                .rev()
                .find(|s| s.frame.frame_id == frame_id)
            else {
                return Err(HitRejectReason::FrameNotFound { frame_id });
            };
            if slot.is_discarded() {
                return Err(HitRejectReason::FrameDiscarded { frame_id });
            }
            if slot.frame.device_gen != self.current_device_gen {
                return Err(HitRejectReason::StaleDeviceGeneration {
                    expected: slot.frame.device_gen,
                    actual: self.current_device_gen,
                });
            }
            if slot.frame.surface_gen != self.current_surface_gen {
                return Err(HitRejectReason::StaleSurfaceGeneration {
                    expected: slot.frame.surface_gen,
                    actual: self.current_surface_gen,
                });
            }
            if !slot.is_confirmed() && !query.allow_predicted_fallback {
                return Err(HitRejectReason::UnconfirmedFrameOnly);
            }
            let frame_time_s = slot.display_time_s();
            if frame_time_s > query.event_time_s {
                return Err(HitRejectReason::FutureFrameHint {
                    frame_id,
                    event_time_s: query.event_time_s,
                    frame_time_s,
                });
            }
            return Ok(slot);
        }

        let mut best_confirmed: Option<&RingSlot> = None;
        let mut best_submitted: Option<&RingSlot> = None;
        let mut oldest_time: Option<f64> = None;

        for slot in &self.slots {
            if slot.is_discarded()
                || slot.frame.surface_gen != self.current_surface_gen
                || slot.frame.device_gen != self.current_device_gen
            {
                continue;
            }
            let t = slot.display_time_s();
            oldest_time = Some(match oldest_time {
                Some(prev) => prev.min(t),
                None => t,
            });
            if t > query.event_time_s {
                continue;
            }
            // Prefer the newest eligible FrameId so an earlier frame with a late host target
            // deadline can never mask a newer eligible frame while idle or unconfirmed.
            let better = |cur: Option<&RingSlot>| match cur {
                None => true,
                Some(prev) => {
                    slot.frame.frame_id > prev.frame.frame_id
                        || (slot.frame.frame_id == prev.frame.frame_id && t > prev.display_time_s())
                }
            };
            match slot.status {
                FrameStatus::Confirmed if better(best_confirmed) => best_confirmed = Some(slot),
                FrameStatus::Submitted if better(best_submitted) => best_submitted = Some(slot),
                _ => {}
            }
        }

        if let Some(conf) = best_confirmed {
            // Bound preference for stale confirmed frames: if a newer submitted frame is already
            // at or past its predicted scanout deadline and `conf` has aged past `max_confirm_lag_s`
            // without a discard signal (e.g. overwritten platform feedback after a stall), prefer
            // the newer frame explicitly tagged `HitTimestampTrust::Predicted`.
            if query.allow_predicted_fallback
                && let Some(sub) = best_submitted
                && sub.frame.frame_id > conf.frame.frame_id
                && query.event_time_s - conf.display_time_s() > self.max_confirm_lag_s
            {
                return Ok(sub);
            }
            return Ok(conf);
        }
        if let Some(sub) = best_submitted {
            if query.allow_predicted_fallback {
                return Ok(sub);
            }
            return Err(HitRejectReason::UnconfirmedFrameOnly);
        }
        if let Some(oldest) = oldest_time
            && query.event_time_s < oldest
            && self.evicted_any
        {
            return Err(HitRejectReason::HistoryEvicted {
                event_time_s: query.event_time_s,
                oldest_time_s: oldest,
            });
        }
        Err(HitRejectReason::NoPresentedFrame)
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
