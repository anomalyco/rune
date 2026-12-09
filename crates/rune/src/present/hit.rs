//! Exact [`PresentedFrame`] hit-testing over a bounded presentation history ring.
//!
//! Hard invariants enforced here:
//! - Prefer actually confirmed scanout timestamps over unconfirmed predicted submissions.
//! - Never select a discarded commit.
//! - Never extrapolate discrete `Press`, `Release`, or `Hover` events.
//! - Extrapolate ONLY an already-captured continuous gesture (`CapturedMove`), clamped to
//!   `max_extrapolation_s` (`<= 0.032 s`) and clamped inside `PopulatedRange` for scroll.
//! - Reject stale or removed target, layer, surface, and device generations.

use std::collections::VecDeque;

use rune_motion::Vec2;

use super::frame::{FrameStatus, PresentedFrame, TimestampKind};
use super::registry::TargetRegistry;
use super::types::{
    DeviceGeneration, FrameId, HARD_MAX_EXTRAPOLATION_S, MAX_HISTORY_CAPACITY, RetainedLayerId,
    SceneGeneration, SurfaceGeneration, TargetGeneration, TargetId,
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
        f.debug_tuple("HistoryGauge").field(&self.0.bytes()).finish()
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

/// Active pointer capture describing an already-captured continuous gesture eligible for
/// clamped extrapolation during a main-thread stall.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CapturedGesture {
    pub target: TargetId,
    pub target_generation: TargetGeneration,
    pub layer: RetainedLayerId,
    pub layer_generation: TargetGeneration,
}

/// Pointer query phase controlling whether clamped gesture extrapolation is permitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PointerQueryKind {
    /// Discrete button/touch press. NEVER extrapolated.
    Press,
    /// Discrete button/touch release. NEVER extrapolated.
    Release,
    /// Uncaptured hover/move sample. NEVER extrapolated.
    Hover,
    /// Continuous move on an already-captured live target. Clamped extrapolation permitted.
    CapturedMove { capture: CapturedGesture },
}

/// Whether hit resolution verifies the resolved target against the current live registry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HitStalenessPolicy {
    /// Reject targets or layers removed or recycled since the sampled frame was presented.
    #[default]
    RejectStaleTargets,
    /// Return raw historical geometry from the selected frame (for debugging or replay tools).
    AllowHistorical,
}

/// Input specification for querying pointer hits against recent [`PresentedFrame`]s.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitQuery {
    pub point: Vec2,
    pub event_time_s: f64,
    pub kind: PointerQueryKind,
    /// Optional explicit frame to test against (still rejects discarded/evicted/stale frames).
    pub frame_hint: Option<FrameId>,
    /// Optional expected `(target, generation)` validated against the live registry.
    pub expected_target: Option<(TargetId, TargetGeneration)>,
    pub expected_surface_gen: Option<SurfaceGeneration>,
    pub expected_device_gen: Option<DeviceGeneration>,
    /// Fall back to unconfirmed submitted frames (tagged [`HitTimestampTrust::Predicted`]) when
    /// no confirmed scanout frame exists at or before `event_time_s`.
    pub allow_predicted_fallback: bool,
    pub staleness: HitStalenessPolicy,
}

impl HitQuery {
    fn base(point: Vec2, event_time_s: f64, kind: PointerQueryKind) -> Self {
        Self {
            point,
            event_time_s,
            kind,
            frame_hint: None,
            expected_target: None,
            expected_surface_gen: None,
            expected_device_gen: None,
            allow_predicted_fallback: true,
            staleness: HitStalenessPolicy::RejectStaleTargets,
        }
    }

    pub fn press(point: Vec2, event_time_s: f64) -> Self {
        Self::base(point, event_time_s, PointerQueryKind::Press)
    }

    pub fn release(point: Vec2, event_time_s: f64) -> Self {
        Self::base(point, event_time_s, PointerQueryKind::Release)
    }

    pub fn hover(point: Vec2, event_time_s: f64) -> Self {
        Self::base(point, event_time_s, PointerQueryKind::Hover)
    }

    pub fn captured_move(point: Vec2, event_time_s: f64, capture: CapturedGesture) -> Self {
        Self::base(point, event_time_s, PointerQueryKind::CapturedMove { capture })
    }

    pub const fn with_frame_hint(mut self, frame_id: FrameId) -> Self {
        self.frame_hint = Some(frame_id);
        self
    }

    pub const fn with_expected_target(
        mut self,
        target: TargetId,
        generation: TargetGeneration,
    ) -> Self {
        self.expected_target = Some((target, generation));
        self
    }

    pub const fn with_expected_surface(mut self, surface_gen: SurfaceGeneration) -> Self {
        self.expected_surface_gen = Some(surface_gen);
        self
    }

    pub const fn with_expected_device(mut self, device_gen: DeviceGeneration) -> Self {
        self.expected_device_gen = Some(device_gen);
        self
    }

    /// Requires a host-confirmed scanout timestamp; never falls back to predicted frames.
    pub const fn confirmed_only(mut self) -> Self {
        self.allow_predicted_fallback = false;
        self
    }

    pub const fn with_staleness(mut self, policy: HitStalenessPolicy) -> Self {
        self.staleness = policy;
        self
    }
}

/// Trust classification of the timestamp used to resolve a [`HitResult`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HitTimestampTrust {
    /// Resolved against a frame with a host-confirmed scanout timestamp (`<= event_time_s`).
    Confirmed,
    /// Resolved against an unconfirmed submitted frame using its predicted target timestamp.
    Predicted,
    /// Clamped forward extrapolation for an already-captured continuous gesture ONLY.
    Extrapolated {
        clamped_dt_s: f64,
        was_clamped: bool,
        base_confirmed: bool,
    },
}

/// Resolved pointer hit against an actually presented frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitResult {
    pub target: TargetId,
    pub target_generation: TargetGeneration,
    pub layer: RetainedLayerId,
    pub layer_generation: TargetGeneration,
    pub frame_id: FrameId,
    pub scene_gen: SceneGeneration,
    pub surface_gen: SurfaceGeneration,
    pub device_gen: DeviceGeneration,
    pub dpi_scale: f32,
    pub window_point: Vec2,
    pub local_point: Vec2,
    pub trust: HitTimestampTrust,
}

/// Explicit rejection reason when a pointer query cannot safely bind to a live target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HitRejectReason {
    InvalidInput,
    NoPresentedFrame,
    FrameDiscarded {
        frame_id: FrameId,
    },
    FrameNotFound {
        frame_id: FrameId,
    },
    HistoryEvicted {
        event_time_s: f64,
        oldest_time_s: f64,
    },
    UnconfirmedFrameOnly,
    StaleSurfaceGeneration {
        expected: SurfaceGeneration,
        actual: SurfaceGeneration,
    },
    StaleDeviceGeneration {
        expected: DeviceGeneration,
        actual: DeviceGeneration,
    },
    StaleTargetGeneration {
        target: TargetId,
        expected: TargetGeneration,
        current: TargetGeneration,
    },
    TargetRemoved {
        target: TargetId,
        expected: TargetGeneration,
    },
    StaleLayerGeneration {
        layer: RetainedLayerId,
        expected: TargetGeneration,
        current: TargetGeneration,
    },
    LayerRemoved {
        layer: RetainedLayerId,
        expected: TargetGeneration,
    },
}

/// Outcome of querying a [`PresentedFrameRing`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HitOutcome {
    Hit(HitResult),
    Miss { frame_id: FrameId, trust: HitTimestampTrust },
    Rejected(HitRejectReason),
}

/// Bounded FIFO ring buffer of recent [`PresentedFrame`]s supporting exact historical hit-testing.
#[derive(Debug)]
pub struct PresentedFrameRing {
    frames: VecDeque<PresentedFrame>,
    capacity: usize,
    evicted_any: bool,
    current_surface_gen: SurfaceGeneration,
    current_device_gen: DeviceGeneration,
    max_extrapolation_s: f64,
    track_gauge: bool,
    gauge: HistoryGauge,
}

impl PresentedFrameRing {
    pub fn new(capacity: usize, max_extrapolation_s: f64, track_gauge: bool) -> Self {
        let cap = capacity.clamp(1, MAX_HISTORY_CAPACITY);
        let max_extrap = if max_extrapolation_s.is_finite() {
            max_extrapolation_s.clamp(0.0, HARD_MAX_EXTRAPOLATION_S)
        } else {
            0.0
        };
        Self {
            frames: VecDeque::with_capacity(cap),
            capacity: cap,
            evicted_any: false,
            current_surface_gen: SurfaceGeneration(0),
            current_device_gen: DeviceGeneration(0),
            max_extrapolation_s: max_extrap,
            track_gauge,
            gauge: HistoryGauge::default(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub fn latest(&self) -> Option<&PresentedFrame> {
        self.frames.back()
    }

    pub fn get(&self, frame_id: FrameId) -> Option<&PresentedFrame> {
        self.frames.iter().rev().find(|f| f.frame_id == frame_id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &PresentedFrame> {
        self.frames.iter()
    }

    /// Pushes a newly submitted frame, returning the oldest evicted frame if at capacity.
    pub fn push(&mut self, frame: PresentedFrame) -> Option<PresentedFrame> {
        if frame.surface_gen > self.current_surface_gen {
            self.current_surface_gen = frame.surface_gen;
        }
        if frame.device_gen > self.current_device_gen {
            self.current_device_gen = frame.device_gen;
        }
        let evicted = if self.frames.len() >= self.capacity {
            self.evicted_any = true;
            self.frames.pop_front()
        } else {
            None
        };
        self.frames.push_back(frame);
        self.update_gauge();
        evicted
    }

    /// Upgrades a submitted frame to [`FrameStatus::Confirmed`] using actual scanout feedback.
    pub fn confirm(&mut self, frame_id: FrameId, actual_present_s: f64) -> bool {
        if !actual_present_s.is_finite() {
            return false;
        }
        for frame in self.frames.iter_mut().rev() {
            if frame.frame_id == frame_id {
                if frame.is_discarded() {
                    return false;
                }
                frame.status = FrameStatus::Confirmed;
                frame.timing.confirmed_present_s = Some(actual_present_s);
                frame.timing.kind = TimestampKind::Confirmed;
                return true;
            }
        }
        false
    }

    /// Marks an unconfirmed submitted frame as [`FrameStatus::Discarded`] so it is never hit.
    pub fn discard(&mut self, frame_id: FrameId) -> bool {
        for frame in self.frames.iter_mut().rev() {
            if frame.frame_id == frame_id {
                if frame.status == FrameStatus::Submitted {
                    frame.status = FrameStatus::Discarded;
                    return true;
                }
                return false;
            }
        }
        false
    }

    /// Updates active surface generation and drains stale-surface frames for fence release.
    pub fn invalidate_surface(
        &mut self,
        surface_gen: SurfaceGeneration,
        evicted_out: &mut Vec<PresentedFrame>,
    ) {
        if surface_gen > self.current_surface_gen {
            self.current_surface_gen = surface_gen;
        }
        let mut keep = VecDeque::with_capacity(self.capacity);
        while let Some(frame) = self.frames.pop_front() {
            if frame.surface_gen == self.current_surface_gen {
                keep.push_back(frame);
            } else {
                evicted_out.push(frame);
            }
        }
        self.frames = keep;
        self.update_gauge();
    }

    /// Updates active device generation and drains stale-device frames for fence release.
    pub fn invalidate_device(
        &mut self,
        device_gen: DeviceGeneration,
        evicted_out: &mut Vec<PresentedFrame>,
    ) {
        if device_gen > self.current_device_gen {
            self.current_device_gen = device_gen;
        }
        let mut keep = VecDeque::with_capacity(self.capacity);
        while let Some(frame) = self.frames.pop_front() {
            if frame.device_gen == self.current_device_gen {
                keep.push_back(frame);
            } else {
                evicted_out.push(frame);
            }
        }
        self.frames = keep;
        self.update_gauge();
    }

    /// Drains all retained frames (for teardown fence release).
    pub fn drain_all(&mut self, evicted_out: &mut Vec<PresentedFrame>) {
        while let Some(frame) = self.frames.pop_front() {
            evicted_out.push(frame);
        }
        self.update_gauge();
    }

    /// Resolves `query` against the frame actually shown to the user at `query.event_time_s`.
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

        let frame = match self.select_frame(query) {
            Ok(f) => f,
            Err(reason) => return HitOutcome::Rejected(reason),
        };

        if let PointerQueryKind::CapturedMove { capture } = query.kind {
            return self.resolve_captured_move(frame, query, capture);
        }

        let trust = if frame.is_confirmed() {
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

        HitOutcome::Miss { frame_id: frame.frame_id, trust }
    }

    fn resolve_captured_move(
        &self,
        frame: &PresentedFrame,
        query: &HitQuery,
        capture: CapturedGesture,
    ) -> HitOutcome {
        let base_confirmed = frame.is_confirmed();
        let base_trust =
            if base_confirmed { HitTimestampTrust::Confirmed } else { HitTimestampTrust::Predicted };
        let Some(entry) =
            frame.hit_order.iter().find(|e| e.layer == capture.layer && e.target == capture.target)
        else {
            return HitOutcome::Miss { frame_id: frame.frame_id, trust: base_trust };
        };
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

        let raw_dt = (query.event_time_s - frame.display_time_s()).max(0.0);
        let clamped_dt = raw_dt.min(self.max_extrapolation_s);
        let mut extrapolated_origin = entry.local_origin;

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
                (clamped_scroll.x - ls.scroll_offset.x, clamped_scroll.y - ls.scroll_offset.y)
            } else {
                (0.0, 0.0)
            };
            extrapolated_origin = Vec2::new(
                entry.local_origin.x + trans_dx - scroll_dx,
                entry.local_origin.y + trans_dy - scroll_dy,
            );
        }

        let trust = if raw_dt > 0.0 && self.max_extrapolation_s > 0.0 {
            HitTimestampTrust::Extrapolated {
                clamped_dt_s: clamped_dt,
                was_clamped: raw_dt > self.max_extrapolation_s,
                base_confirmed,
            }
        } else {
            base_trust
        };

        HitOutcome::Hit(HitResult {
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
                query.point.x - extrapolated_origin.x,
                query.point.y - extrapolated_origin.y,
            ),
            trust,
        })
    }

    fn select_frame(&self, query: &HitQuery) -> Result<&PresentedFrame, HitRejectReason> {
        if let Some(frame_id) = query.frame_hint {
            let Some(frame) = self.get(frame_id) else {
                return Err(HitRejectReason::FrameNotFound { frame_id });
            };
            if frame.is_discarded() {
                return Err(HitRejectReason::FrameDiscarded { frame_id });
            }
            if frame.device_gen != self.current_device_gen {
                return Err(HitRejectReason::StaleDeviceGeneration {
                    expected: frame.device_gen,
                    actual: self.current_device_gen,
                });
            }
            if frame.surface_gen != self.current_surface_gen {
                return Err(HitRejectReason::StaleSurfaceGeneration {
                    expected: frame.surface_gen,
                    actual: self.current_surface_gen,
                });
            }
            if !frame.is_confirmed() && !query.allow_predicted_fallback {
                return Err(HitRejectReason::UnconfirmedFrameOnly);
            }
            return Ok(frame);
        }

        let mut best_confirmed: Option<&PresentedFrame> = None;
        let mut best_submitted: Option<&PresentedFrame> = None;
        let mut oldest_time: Option<f64> = None;

        for frame in &self.frames {
            if frame.status == FrameStatus::Discarded
                || frame.surface_gen != self.current_surface_gen
                || frame.device_gen != self.current_device_gen
            {
                continue;
            }
            let t = frame.display_time_s();
            oldest_time = Some(match oldest_time {
                Some(prev) => prev.min(t),
                None => t,
            });
            if t > query.event_time_s {
                continue;
            }
            match frame.status {
                FrameStatus::Confirmed => {
                    let take = match best_confirmed {
                        None => true,
                        Some(cur) => {
                            let ct = cur.display_time_s();
                            t > ct || (t == ct && frame.frame_id > cur.frame_id)
                        }
                    };
                    if take {
                        best_confirmed = Some(frame);
                    }
                }
                FrameStatus::Submitted => {
                    let take = match best_submitted {
                        None => true,
                        Some(cur) => {
                            let ct = cur.display_time_s();
                            t > ct || (t == ct && frame.frame_id > cur.frame_id)
                        }
                    };
                    if take {
                        best_submitted = Some(frame);
                    }
                }
                FrameStatus::Discarded => {}
            }
        }

        if let Some(frame) = best_confirmed {
            return Ok(frame);
        }
        if let Some(frame) = best_submitted {
            if query.allow_predicted_fallback {
                return Ok(frame);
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

    /// Copies the ring contents for non-blocking mirror publication without double-counting gauges.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn copy_from_without_gauge(&mut self, src: &Self) {
        self.frames.clear();
        self.frames.extend(src.frames.iter().cloned());
        self.capacity = src.capacity;
        self.evicted_any = src.evicted_any;
        self.current_surface_gen = src.current_surface_gen;
        self.current_device_gen = src.current_device_gen;
        self.max_extrapolation_s = src.max_extrapolation_s;
    }

    pub fn approx_heap_bytes(&self) -> usize {
        let inner: usize = self.frames.iter().map(PresentedFrame::approx_heap_bytes).sum();
        self.frames.capacity() * core::mem::size_of::<PresentedFrame>() + inner
    }

    fn update_gauge(&mut self) {
        if self.track_gauge && procwatch::gauges_enabled() {
            let bytes = self.approx_heap_bytes();
            self.gauge.set(bytes);
        }
    }
}