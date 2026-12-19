//! Pointer hit-test query descriptors, trust classifications, results, and explicit rejection
//! reasons evaluated against [`crate::PresentedFrameRing`].

use rune_motion::Vec2;

use super::geom::PresentRect;
use super::types::{
    DeviceGeneration, FrameId, RetainedLayerId, SceneGeneration, SurfaceGeneration,
    TargetGeneration, TargetId,
};

/// Active pointer capture describing an already-captured continuous gesture eligible for
/// clamped extrapolation during a main-thread stall.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CapturedGesture {
    pub target: TargetId,
    pub target_generation: TargetGeneration,
    pub layer: RetainedLayerId,
    pub layer_generation: TargetGeneration,
    /// Whether the captured target sits inside a stationary span (e.g. a clamped sticky header)
    /// and is exempt from the layer's scroll offset during fallback placement and extrapolation.
    pub stationary: bool,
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

/// Input specification for querying pointer hits against recent [`crate::PresentedFrame`]s.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitQuery {
    pub point: Vec2,
    pub event_time_s: f64,
    pub kind: PointerQueryKind,
    /// Optional explicit frame to test against (still rejects discarded, future, evicted, or
    /// stale-generation frames).
    pub frame_hint: Option<FrameId>,
    /// Optional expected `(target, generation)` validated against the live registry.
    pub expected_target: Option<(TargetId, TargetGeneration)>,
    pub expected_surface_gen: Option<SurfaceGeneration>,
    pub expected_device_gen: Option<DeviceGeneration>,
    /// Optional content-local rect for keeping a [`PointerQueryKind::CapturedMove`] drag alive
    /// when the captured target temporarily scrolls outside the layer's clip rect.
    pub captured_local_rect: Option<PresentRect>,
    /// Fall back to unconfirmed submitted frames (tagged [`HitTimestampTrust::Predicted`]) when
    /// no fresh confirmed scanout frame exists at or before `event_time_s`.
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
            captured_local_rect: None,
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
        Self::base(
            point,
            event_time_s,
            PointerQueryKind::CapturedMove { capture },
        )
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

    /// Keeps a captured continuous gesture alive if its target scrolls out of the layer clip by
    /// reconstructing its local origin from `local_rect` and the live sampled layer bounds.
    pub const fn with_captured_local_rect(mut self, local_rect: PresentRect) -> Self {
        self.captured_local_rect = Some(local_rect);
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
    /// Resolved against an unconfirmed submitted frame using its predicted scanout deadline.
    Predicted,
    /// Clamped forward extrapolation for an already-captured continuous gesture with non-zero
    /// unpinned velocity.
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
    /// Whether the resolved target sits inside a stationary span (exempt from layer scroll offset).
    pub stationary: bool,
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
    /// Explicit `frame_hint` references a frame whose display timestamp is after `event_time_s`.
    FutureFrameHint {
        frame_id: FrameId,
        event_time_s: f64,
        frame_time_s: f64,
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

/// Outcome of querying a [`crate::PresentedFrameRing`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HitOutcome {
    Hit(HitResult),
    Miss {
        frame_id: FrameId,
        trust: HitTimestampTrust,
    },
    Rejected(HitRejectReason),
}
