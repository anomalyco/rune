//! Phase 1 GPU pose-only retained scroll fast path: explicit state machine, painted coverage
//! provenance, immutable [`PosePlan`] descriptor, and admission/rejection telemetry.

use rune_motion::{NodeId, Vec2};
use rune_paint::{Instance, Kind};

use super::composite::{sample_outer_clip_px, sample_translation_px};
use super::content::{LayerContentKey, RetainedLayerContent};
use super::frame::LayerSample;
use super::geom::{PopulatedRange, PresentRect};
use super::types::{
    CompositingMode, DeviceGeneration, FrameId, RetainedLayerId, SceneGeneration,
    SurfaceGeneration, TargetGeneration, sanitize_scale,
};
use super::virtual_window::VirtualWindowCertificate;

/// Phase 1 resource bound: at most one armed retained pose layer per window.
pub const POSE_MAX_ARMED_LAYERS: usize = 1;

/// Phase 1 resource bound: maximum retained GPU instances admitted into one armed pose range
/// (`65,536 * 128 B = 8 MiB`). Larger subtrees fall back cleanly to the full path.
pub const POSE_MAX_RETAINED_INSTANCES: usize = 65_536;

/// Exact GPU payload size of one pose projection uniform (`vec4<f32>` = 16 bytes).
pub const POSE_PROJECTION_UNIFORM_BYTES: u64 = 16;

/// Maximum scroll-capture overscan per scrolling side, in viewports.
pub const POSE_MAX_CAPTURE_OVERSCAN_VP: f32 = 8.0;

/// Minimum scroll-capture overscan floor per scrolling side, in logical points.
pub const POSE_MIN_CAPTURE_OVERSCAN_PT: f32 = 1_024.0;

/// Bit flag in [`PaintedCoverage::scroll_axes_mask`] marking an active horizontal scroll axis.
pub const POSE_AXIS_X: u8 = 1 << 0;

/// Bit flag in [`PaintedCoverage::scroll_axes_mask`] marking an active vertical scroll axis.
pub const POSE_AXIS_Y: u8 = 1 << 1;

/// Tolerance in device pixels when verifying that an outer rectangular clip aligns with an
/// integer hardware scissor rectangle (absorbs `(px / scale) * scale` float round-trip noise).
const SCISSOR_INT_EPS_PX: f32 = 1e-2;

/// Tolerance in logical points when checking painted coverage boundaries so exact start/end
/// offsets do not reject spuriously due to float rounding.
const COVERAGE_BOUND_EPS_PT: f32 = 1e-3;

/// Provenance of the outer rectangular clip removed when capturing a retained layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ClipProvenance {
    /// Outer ancestor clip was strictly open (`NO_CLIP`) at capture, every captured instance has
    /// `fade == [0; 4]`, and all remaining closed clip edges are proven inner clips.
    ProvenFixedRect,
    /// Outer and inner clip provenance cannot be separated safely; decline the pose-only fast path.
    #[default]
    AmbiguousOuterClip,
}

/// Painted coverage and structural eligibility metadata recorded when capturing a retained layer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PaintedCoverage {
    /// Contiguous content-local coordinate interval `[min_x, max_x] × [min_y, max_y]` actually
    /// painted without culling during capture (narrowed strictly away from culled descendants,
    /// omitted text lines/paragraphs/inline images, and unmounted virtual spacer padding).
    pub painted_interval: PopulatedRange,
    /// Conservative union of painted instance bounds in content-local logical points.
    pub painted_bounds: PresentRect,
    /// `true` when at least one non-empty descendant or leaf run in the retained subtree was
    /// culled or omitted during capture.
    pub culled_any: bool,
    /// Number of enclosing `Kind::Layer` scopes around the retained root (`0` = direct window pass).
    pub enclosing_layer_depth: usize,
    /// `true` when the captured slice contains any `Kind::Layer`, `Kind::LayerEnd`, `Kind::Effect`,
    /// or `Kind::BackdropBlur` instance.
    pub has_inner_layers_or_effects: bool,
    /// `true` when a descendant carries scroll/layout/visibility/intersection observers, a
    /// descendant virtual list, a cached raster scope, a focused text input/caret, or an external
    /// anchored overlay/popover targeting the scrolled subtree.
    pub has_pose_blocking_descendants: bool,
    /// Provenance of the outer clip removed at capture.
    pub clip_provenance: ClipProvenance,
    /// Bitmask of active scrolling axes (`POSE_AXIS_X`, `POSE_AXIS_Y`) whose full viewport extent
    /// must fit inside [`Self::painted_interval`].
    pub scroll_axes_mask: u8,
    /// `true` when the scroll viewport's own stationary box (background, border, shadows) and root
    /// wheel/hit targets remained in the fixed non-posed prefix `0..prefix_end`.
    pub fixed_viewport_box: bool,
}

impl PaintedCoverage {
    /// Builds coverage metadata for a direct window-pass capture with known painted interval.
    #[inline]
    pub const fn proven(
        painted_interval: PopulatedRange,
        painted_bounds: PresentRect,
        culled_any: bool,
        enclosing_layer_depth: usize,
        has_inner_layers_or_effects: bool,
    ) -> Self {
        let has_x = painted_interval.max_x > painted_interval.min_x;
        let has_y = painted_interval.max_y > painted_interval.min_y;
        let scroll_axes_mask = match (has_x, has_y) {
            (true, true) => POSE_AXIS_X | POSE_AXIS_Y,
            (true, false) => POSE_AXIS_X,
            (false, true) => POSE_AXIS_Y,
            (false, false) => POSE_AXIS_X | POSE_AXIS_Y,
        };
        Self {
            painted_interval,
            painted_bounds,
            culled_any,
            enclosing_layer_depth,
            has_inner_layers_or_effects,
            has_pose_blocking_descendants: false,
            clip_provenance: ClipProvenance::ProvenFixedRect,
            scroll_axes_mask,
            fixed_viewport_box: false,
        }
    }

    /// Sets which axes actively scroll and therefore require full viewport containment.
    #[inline]
    pub const fn with_scroll_axes(mut self, scrolls_x: bool, scrolls_y: bool) -> Self {
        self.scroll_axes_mask =
            (if scrolls_x { POSE_AXIS_X } else { 0 }) | (if scrolls_y { POSE_AXIS_Y } else { 0 });
        self
    }

    /// Marks whether the scroll viewport's own stationary box remained in the fixed prefix.
    #[inline]
    pub const fn with_fixed_viewport_box(mut self, fixed: bool) -> Self {
        self.fixed_viewport_box = fixed;
        self
    }

    /// Returns `true` when horizontal scrolling requires full viewport width containment.
    #[inline]
    pub const fn scrolls_x(&self) -> bool {
        (self.scroll_axes_mask & POSE_AXIS_X) != 0
    }

    /// Returns `true` when vertical scrolling requires full viewport height containment.
    #[inline]
    pub const fn scrolls_y(&self) -> bool {
        (self.scroll_axes_mask & POSE_AXIS_Y) != 0
    }

    /// Validates whether this captured layer satisfies the static direct-pose invariants.
    pub fn validate_direct_pose(&self, instance_count: usize) -> Result<(), PoseRejectReason> {
        if instance_count == 0 {
            return Err(PoseRejectReason::EmptyOrClippedOut);
        }
        if instance_count > POSE_MAX_RETAINED_INSTANCES {
            return Err(PoseRejectReason::ResourceBudgetExceeded);
        }
        if self.enclosing_layer_depth > 0 {
            return Err(PoseRejectReason::EnclosingLayer);
        }
        if self.has_inner_layers_or_effects {
            return Err(PoseRejectReason::InnerLayersOrEffects);
        }
        if self.has_pose_blocking_descendants {
            return Err(PoseRejectReason::UnsupportedSubtree);
        }
        if self.clip_provenance != ClipProvenance::ProvenFixedRect {
            return Err(PoseRejectReason::AmbiguousOuterClip);
        }
        Ok(())
    }

    /// Returns `true` when scrolling to `offset` with `viewport` size fits the full candidate
    /// viewport along every active scrolling axis inside [`Self::painted_interval`] (never
    /// allowing `offset_bounds` to collapse an interval shorter than `viewport` onto its minimum).
    #[inline]
    pub fn covers_scroll_offset(&self, offset: Vec2, viewport: Vec2) -> bool {
        if !offset.x.is_finite()
            || !offset.y.is_finite()
            || !viewport.x.is_finite()
            || !viewport.y.is_finite()
            || self.painted_bounds.is_empty()
        {
            return false;
        }
        let vw = viewport.x.max(0.0);
        let vh = viewport.y.max(0.0);
        let has_x_span = self.painted_interval.max_x > self.painted_interval.min_x;
        let has_y_span = self.painted_interval.max_y > self.painted_interval.min_y;
        let req_vw = self.scrolls_x() && (has_x_span || self.culled_any || !has_y_span);
        let req_vh = self.scrolls_y() && (has_y_span || self.culled_any || !has_x_span);
        let x_ok = if req_vw {
            offset.x >= self.painted_interval.min_x - COVERAGE_BOUND_EPS_PT
                && offset.x + vw <= self.painted_interval.max_x + COVERAGE_BOUND_EPS_PT
        } else {
            offset.x >= self.painted_interval.min_x - COVERAGE_BOUND_EPS_PT
                && offset.x <= self.painted_interval.max_x + COVERAGE_BOUND_EPS_PT
        };
        let y_ok = if req_vh {
            offset.y >= self.painted_interval.min_y - COVERAGE_BOUND_EPS_PT
                && offset.y + vh <= self.painted_interval.max_y + COVERAGE_BOUND_EPS_PT
        } else {
            offset.y >= self.painted_interval.min_y - COVERAGE_BOUND_EPS_PT
                && offset.y <= self.painted_interval.max_y + COVERAGE_BOUND_EPS_PT
        };
        x_ok && y_ok
    }
}

/// Scans `instances` to determine whether any instance requires an inner layer, effect, or
/// backdrop-blur pass.
#[inline]
pub fn slice_has_layers_or_effects(instances: &[Instance]) -> bool {
    instances.iter().any(|inst| {
        matches!(
            inst.kind(),
            Some(Kind::Layer | Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur)
        )
    })
}

/// Exact reason a wheel or pose-only frame was declined and routed to the full commit/splice path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PoseRejectReason {
    NoArmedLayer = 0,
    MultipleRetainedLayers = 1,
    NonDirectCompositing = 2,
    OutsidePaintedCoverage = 3,
    AmbiguousOuterClip = 4,
    FractionalOuterClip = 5,
    EnclosingLayer = 6,
    InnerLayersOrEffects = 7,
    ResourceBudgetExceeded = 8,
    UnrelatedDirtyOrCommit = 9,
    ScrollChainHandoff = 10,
    UnsupportedSubtree = 11,
    GenerationMismatch = 12,
    ViewportOrDpiChanged = 13,
    AtlasOrBindingChanged = 14,
    CompositorOrEffectPass = 15,
    PostCompositeOverlay = 16,
    SurfaceOrDeviceLost = 17,
    SubmitFailed = 18,
    EmptyOrClippedOut = 19,
    DragOrResizeActive = 20,
    WheelHandlerOrModifier = 21,
}

impl PoseRejectReason {
    /// Total number of distinct [`PoseRejectReason`] variants.
    pub const COUNT: usize = 22;

    /// Stable snake_case identifier for diagnostics and telemetry exports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoArmedLayer => "no_armed_layer",
            Self::MultipleRetainedLayers => "multiple_retained_layers",
            Self::NonDirectCompositing => "non_direct_compositing",
            Self::OutsidePaintedCoverage => "outside_painted_coverage",
            Self::AmbiguousOuterClip => "ambiguous_outer_clip",
            Self::FractionalOuterClip => "fractional_outer_clip",
            Self::EnclosingLayer => "enclosing_layer",
            Self::InnerLayersOrEffects => "inner_layers_or_effects",
            Self::ResourceBudgetExceeded => "resource_budget_exceeded",
            Self::UnrelatedDirtyOrCommit => "unrelated_dirty_or_commit",
            Self::ScrollChainHandoff => "scroll_chain_handoff",
            Self::UnsupportedSubtree => "unsupported_subtree",
            Self::GenerationMismatch => "generation_mismatch",
            Self::ViewportOrDpiChanged => "viewport_or_dpi_changed",
            Self::AtlasOrBindingChanged => "atlas_or_binding_changed",
            Self::CompositorOrEffectPass => "compositor_or_effect_pass",
            Self::PostCompositeOverlay => "post_composite_overlay",
            Self::SurfaceOrDeviceLost => "surface_or_device_lost",
            Self::SubmitFailed => "submit_failed",
            Self::EmptyOrClippedOut => "empty_or_clipped_out",
            Self::DragOrResizeActive => "drag_or_resize_active",
            Self::WheelHandlerOrModifier => "wheel_handler_or_modifier",
        }
    }
}

/// Admission and exact rejection-reason counters for the GPU pose-only retained scroll fast path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoseTelemetry {
    /// Total wheel frames evaluated against the pose-only fast path.
    pub wheel_frames_total: u64,
    /// Total frames admitted and submitted through the 16 B GPU pose-only path.
    pub pose_only_frames: u64,
    /// Total 16-byte GPU pose projection uniform writes recorded for admitted frames.
    pub pose_only_16b_writes: u64,
    /// Total payload bytes written for pose projection uniforms (`pose_only_16b_writes * 16`).
    pub pose_only_bytes_written: u64,
    /// Total pose-only attempts or wheel frames rejected back to full commit/splice.
    pub rejected_total: u64,
    /// Per-reason rejection counters indexed by `PoseRejectReason as usize`.
    pub rejections: [u64; PoseRejectReason::COUNT],
}

impl PoseTelemetry {
    #[inline]
    pub fn record_wheel_frame(&mut self) {
        self.wheel_frames_total = self.wheel_frames_total.saturating_add(1);
    }

    #[inline]
    pub fn record_admitted(&mut self, wrote_uniform: bool) {
        self.pose_only_frames = self.pose_only_frames.saturating_add(1);
        if wrote_uniform {
            self.pose_only_16b_writes = self.pose_only_16b_writes.saturating_add(1);
            self.pose_only_bytes_written = self
                .pose_only_bytes_written
                .saturating_add(POSE_PROJECTION_UNIFORM_BYTES);
        }
    }

    #[inline]
    pub fn record_rejected(&mut self, reason: PoseRejectReason) {
        self.rejected_total = self.rejected_total.saturating_add(1);
        let idx = reason as usize;
        self.rejections[idx] = self.rejections[idx].saturating_add(1);
    }

    #[inline]
    pub const fn rejection_count(&self, reason: PoseRejectReason) -> u64 {
        self.rejections[reason as usize]
    }

    /// Fraction of evaluated frames (`admitted + rejected`) admitted onto the pose-only path.
    #[inline]
    pub fn admission_rate(&self) -> f64 {
        let total = self.pose_only_frames.saturating_add(self.rejected_total);
        if total == 0 {
            0.0
        } else {
            self.pose_only_frames as f64 / total as f64
        }
    }
}

/// Immutable metadata describing one armed direct source-over retained layer uploaded into the
/// window's GPU instance buffer at `[prefix_end .. prefix_end + retained_len)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArmedPoseLayer {
    pub layer_id: RetainedLayerId,
    pub layer_generation: TargetGeneration,
    pub root_node: NodeId,
    pub content_key: LayerContentKey,
    pub scene_gen: SceneGeneration,
    pub surface_gen: SurfaceGeneration,
    pub device_gen: DeviceGeneration,
    pub viewport: PresentRect,
    pub dpi_scale: f32,
    pub base_bounds: PresentRect,
    pub prefix_end: u32,
    pub retained_len: u32,
    pub total_instances: u32,
    pub base_scroll_offset: Vec2,
    pub painted_coverage: PaintedCoverage,
    pub virtual_window: Option<VirtualWindowCertificate>,
    pub atlas_epoch: u64,
    pub binding_epoch: u64,
    pub last_frame_id: FrameId,
    pub last_scroll_offset: Vec2,
    pub last_translation: Vec2,
}

/// Validated, zero-allocation GPU draw plan for one pose-only window frame (`[prefix, retained, suffix]`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PosePlan {
    /// Exact [`FrameId`] latched at prepare time and carried through submit/settle (never re-queried).
    pub encoded_frame_id: FrameId,
    pub layer_id: RetainedLayerId,
    pub content_key: LayerContentKey,
    pub prefix_end: u32,
    pub retained_start: u32,
    pub retained_end: u32,
    pub total_instances: u32,
    /// 16-byte GPU projection uniform `[-dx_px, -dy_px, 0.0, 0.0]` (`projection.z == 0.0`).
    pub projection: [f32; 4],
    /// Fixed device-space scissor `[x, y, width, height]` matching the hard rectangular outer clip.
    pub scissor_px: [u32; 4],
}

/// Explicit lifecycle state machine for the Phase 1 GPU pose-only fast path.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PoseFastPathState {
    /// Standard full commit / CPU-splice path; no retained layer armed for GPU pose writes.
    #[default]
    Full,
    /// One immutable direct source-over retained layer is armed in the GPU instance buffer.
    Armed(ArmedPoseLayer),
    /// One pose frame (`plan.encoded_frame_id`) has been latched and prepared for GPU submission.
    PosePending {
        armed: ArmedPoseLayer,
        plan: PosePlan,
        target_scroll_offset: Vec2,
        target_translation: Vec2,
    },
    /// Pose fast path was invalidated (e.g. viewport crossed painted coverage); waiting for a full
    /// UI commit to materialize fresh content at `authoritative_offset`.
    Reconcile {
        authoritative_offset: Vec2,
        residual_delta: Vec2,
        reason: PoseRejectReason,
    },
}

impl PoseFastPathState {
    /// Returns the armed layer metadata when currently `Armed`.
    #[inline]
    pub const fn armed(&self) -> Option<&ArmedPoseLayer> {
        match self {
            Self::Armed(a) => Some(a),
            Self::Full | Self::PosePending { .. } | Self::Reconcile { .. } => None,
        }
    }

    /// Returns the armed or pending layer metadata while a GPU pose layout is resident.
    #[inline]
    pub const fn armed_or_pending(&self) -> Option<&ArmedPoseLayer> {
        match self {
            Self::Armed(a) | Self::PosePending { armed: a, .. } => Some(a),
            Self::Full | Self::Reconcile { .. } => None,
        }
    }

    /// Returns the currently pending [`PosePlan`] awaiting GPU submission, if any.
    #[inline]
    pub const fn pending_plan(&self) -> Option<PosePlan> {
        match self {
            Self::PosePending { plan, .. } => Some(*plan),
            Self::Full | Self::Armed(_) | Self::Reconcile { .. } => None,
        }
    }
}

/// Validated inputs supplied to [`PoseFastPathEvent::BeginPose`] for one latched frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoseFrameInput {
    pub frame_id: FrameId,
    pub scene_gen: SceneGeneration,
    pub surface_gen: SurfaceGeneration,
    pub device_gen: DeviceGeneration,
    pub viewport: PresentRect,
    pub dpi_scale: f32,
    pub target_size_px: [u32; 2],
    pub atlas_epoch: u64,
    pub binding_epoch: u64,
    pub sample: LayerSample,
}

/// Events driving [`step_pose_fast_path`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PoseFastPathEvent {
    /// Arm one validated direct source-over retained layer after a full commit.
    Arm(ArmedPoseLayer),
    /// Validate one latched [`PresentedFrame`] sample and enter `PosePending` with a [`PosePlan`].
    BeginPose(PoseFrameInput),
    /// GPU command buffer encoding and queue submission succeeded for `encoded_frame_id`.
    SubmitSucceeded { encoded_frame_id: FrameId },
    /// Frame encoding, acquire, or GPU submission failed; retire `encoded_frame_id` without settling.
    SubmitFailed {
        encoded_frame_id: FrameId,
        reason: PoseRejectReason,
    },
    /// Invalidate any armed/pending state and drop back to `Reconcile` or `Full`.
    Invalidate {
        reason: PoseRejectReason,
        authoritative_offset: Option<Vec2>,
        residual_delta: Vec2,
    },
    /// A normal full commit completed, clearing any `Reconcile` state back to `Full`.
    CommittedFull,
}

/// Caller-executed effects returned by [`step_pose_fast_path`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PoseFastPathEffect {
    None,
    /// Write the 16 B projection uniform and draw `[prefix, posed_retained, suffix]`.
    DrawPose(PosePlan),
    /// Retire the failed/abandoned `encoded_frame_id` and optionally release GPU pose bindings.
    RetireEncodedPose {
        encoded_frame_id: FrameId,
        release_gpu: bool,
    },
    /// Release extra GPU pose buffers/bind groups on invalidation/rest/trim.
    ReleaseGpuBindings,
    /// Drop to full UI materialization with the authoritative scroll offset and residual delta.
    RequestFullCommit {
        authoritative_offset: Option<Vec2>,
        residual_delta: Vec2,
        reason: PoseRejectReason,
    },
}

/// Converts a device-pixel outer clip `[x0, y0, x1, y1]` to an exact integer hardware scissor
/// `[x, y, width, height]` inside `target_size`, rejecting fractional or empty outer clips so
/// hardware scissor clipping stays bit-exact against fragment `clip_alpha`.
pub fn outer_clip_to_integer_scissor(
    outer_clip_px: [f32; 4],
    target_size: [u32; 2],
) -> Result<[u32; 4], PoseRejectReason> {
    if target_size[0] == 0 || target_size[1] == 0 || !outer_clip_px.iter().all(|v| v.is_finite()) {
        return Err(PoseRejectReason::EmptyOrClippedOut);
    }
    let tw = target_size[0] as f32;
    let th = target_size[1] as f32;
    let clamped = [
        outer_clip_px[0].clamp(0.0, tw),
        outer_clip_px[1].clamp(0.0, th),
        outer_clip_px[2].clamp(0.0, tw),
        outer_clip_px[3].clamp(0.0, th),
    ];
    if clamped[2] <= clamped[0] || clamped[3] <= clamped[1] {
        return Err(PoseRejectReason::EmptyOrClippedOut);
    }
    for edge in clamped {
        if (edge - edge.round()).abs() > SCISSOR_INT_EPS_PX {
            return Err(PoseRejectReason::FractionalOuterClip);
        }
    }
    let x0 = (clamped[0].round() as u32).min(target_size[0]);
    let y0 = (clamped[1].round() as u32).min(target_size[1]);
    let x1 = (clamped[2].round() as u32).min(target_size[0]);
    let y1 = (clamped[3].round() as u32).min(target_size[1]);
    if x1 <= x0 || y1 <= y0 {
        return Err(PoseRejectReason::EmptyOrClippedOut);
    }
    Ok([x0, y0, x1 - x0, y1 - y0])
}

/// Computes the 16-byte GPU projection uniform `[-dx_px, -dy_px, 0.0, 0.0]` relative to
/// `base_scroll_offset` (never accumulated rounded pixels), preserving `projection.z == 0.0` so
/// `shader.wgsl` keeps direct-byte rounding and full window viewport dimensions.
#[inline]
pub fn compute_pose_projection_from_base(
    sample: &LayerSample,
    base_scroll_offset: Vec2,
    dpi_scale: f32,
) -> [f32; 4] {
    let s = sanitize_scale(dpi_scale);
    let scroll_dx = sample.snapped_scroll_offset.x - base_scroll_offset.x;
    let scroll_dy = sample.snapped_scroll_offset.y - base_scroll_offset.y;
    let dx_pt = sample.snapped_translation.x - scroll_dx;
    let dy_pt = sample.snapped_translation.y - scroll_dy;
    let (dx_px, dy_px) = if !sample.has_active_motion {
        ((dx_pt * s).round(), (dy_pt * s).round())
    } else {
        (dx_pt * s, dy_pt * s)
    };
    let clean = |v: f32| if v == 0.0 { 0.0 } else { v };
    [clean(-dx_px), clean(-dy_px), 0.0, 0.0]
}

/// Computes the 16-byte GPU projection uniform for `(sample, content, dpi_scale)`.
#[inline]
pub fn compute_pose_projection(
    sample: &LayerSample,
    content: &RetainedLayerContent,
    dpi_scale: f32,
) -> [f32; 4] {
    let (dx_px, dy_px) = sample_translation_px(sample, content, dpi_scale);
    let clean = |v: f32| if v == 0.0 { 0.0 } else { v };
    [clean(-dx_px), clean(-dy_px), 0.0, 0.0]
}

/// Pure explicit state-machine transition for the Phase 1 GPU pose-only retained scroll fast path.
pub fn step_pose_fast_path(
    state: &mut PoseFastPathState,
    event: PoseFastPathEvent,
    telemetry: &mut PoseTelemetry,
) -> PoseFastPathEffect {
    match event {
        PoseFastPathEvent::Arm(armed) => {
            if let Err(reason) = armed
                .painted_coverage
                .validate_direct_pose(armed.retained_len as usize)
            {
                telemetry.record_rejected(reason);
                *state = PoseFastPathState::Full;
                return PoseFastPathEffect::ReleaseGpuBindings;
            }
            *state = PoseFastPathState::Armed(armed);
            PoseFastPathEffect::None
        }
        PoseFastPathEvent::BeginPose(input) => {
            let armed = match *state {
                PoseFastPathState::Armed(a) => a,
                PoseFastPathState::PosePending { plan, .. } => {
                    telemetry.record_rejected(PoseRejectReason::SubmitFailed);
                    *state = PoseFastPathState::Full;
                    return PoseFastPathEffect::RetireEncodedPose {
                        encoded_frame_id: plan.encoded_frame_id,
                        release_gpu: true,
                    };
                }
                PoseFastPathState::Full | PoseFastPathState::Reconcile { .. } => {
                    telemetry.record_rejected(PoseRejectReason::NoArmedLayer);
                    return PoseFastPathEffect::RequestFullCommit {
                        authoritative_offset: None,
                        residual_delta: Vec2::ZERO,
                        reason: PoseRejectReason::NoArmedLayer,
                    };
                }
            };
            if let Err(reason) = validate_pose_input(&armed, &input) {
                telemetry.record_rejected(reason);
                let auth = (reason == PoseRejectReason::OutsidePaintedCoverage)
                    .then_some(input.sample.snapped_scroll_offset);
                *state = if let Some(offset) = auth {
                    PoseFastPathState::Reconcile {
                        authoritative_offset: offset,
                        residual_delta: Vec2::ZERO,
                        reason,
                    }
                } else {
                    PoseFastPathState::Full
                };
                return PoseFastPathEffect::RequestFullCommit {
                    authoritative_offset: auth,
                    residual_delta: Vec2::ZERO,
                    reason,
                };
            }
            let Some(outer_clip_px) =
                sample_outer_clip_px(&input.sample, input.viewport, input.dpi_scale)
            else {
                telemetry.record_rejected(PoseRejectReason::EmptyOrClippedOut);
                *state = PoseFastPathState::Full;
                return PoseFastPathEffect::RequestFullCommit {
                    authoritative_offset: None,
                    residual_delta: Vec2::ZERO,
                    reason: PoseRejectReason::EmptyOrClippedOut,
                };
            };
            let scissor_px =
                match outer_clip_to_integer_scissor(outer_clip_px, input.target_size_px) {
                    Ok(s) => s,
                    Err(reason) => {
                        telemetry.record_rejected(reason);
                        *state = PoseFastPathState::Full;
                        return PoseFastPathEffect::RequestFullCommit {
                            authoritative_offset: None,
                            residual_delta: Vec2::ZERO,
                            reason,
                        };
                    }
                };
            let projection = compute_pose_projection_from_base(
                &input.sample,
                armed.base_scroll_offset,
                input.dpi_scale,
            );
            let plan = PosePlan {
                encoded_frame_id: input.frame_id,
                layer_id: armed.layer_id,
                content_key: armed.content_key,
                prefix_end: armed.prefix_end,
                retained_start: armed.prefix_end,
                retained_end: armed.prefix_end.saturating_add(armed.retained_len),
                total_instances: armed.total_instances,
                projection,
                scissor_px,
            };
            *state = PoseFastPathState::PosePending {
                armed,
                plan,
                target_scroll_offset: input.sample.snapped_scroll_offset,
                target_translation: input.sample.snapped_translation,
            };
            PoseFastPathEffect::DrawPose(plan)
        }
        PoseFastPathEvent::SubmitSucceeded { encoded_frame_id } => match *state {
            PoseFastPathState::PosePending {
                mut armed,
                plan,
                target_scroll_offset,
                target_translation,
            } if plan.encoded_frame_id == encoded_frame_id => {
                armed.last_frame_id = encoded_frame_id;
                armed.last_scroll_offset = target_scroll_offset;
                armed.last_translation = target_translation;
                *state = PoseFastPathState::Armed(armed);
                telemetry.record_admitted(true);
                PoseFastPathEffect::None
            }
            PoseFastPathState::PosePending { plan, .. } => {
                // Mismatched encoded ID: never settle the wrong pose frame; retire and fall back.
                telemetry.record_rejected(PoseRejectReason::SubmitFailed);
                *state = PoseFastPathState::Full;
                PoseFastPathEffect::RetireEncodedPose {
                    encoded_frame_id: plan.encoded_frame_id,
                    release_gpu: true,
                }
            }
            _ => PoseFastPathEffect::None,
        },
        PoseFastPathEvent::SubmitFailed {
            encoded_frame_id,
            reason,
        } => {
            telemetry.record_rejected(reason);
            let retire_id = match *state {
                PoseFastPathState::PosePending { plan, .. } => plan.encoded_frame_id,
                _ => encoded_frame_id,
            };
            *state = PoseFastPathState::Full;
            PoseFastPathEffect::RetireEncodedPose {
                encoded_frame_id: retire_id,
                release_gpu: true,
            }
        }
        PoseFastPathEvent::Invalidate {
            reason,
            authoritative_offset,
            residual_delta,
        } => {
            telemetry.record_rejected(reason);
            let pending_id = match *state {
                PoseFastPathState::PosePending { plan, .. } => Some(plan.encoded_frame_id),
                _ => None,
            };
            *state = match authoritative_offset {
                Some(offset) => PoseFastPathState::Reconcile {
                    authoritative_offset: offset,
                    residual_delta,
                    reason,
                },
                None => PoseFastPathState::Full,
            };
            if let Some(encoded_frame_id) = pending_id {
                PoseFastPathEffect::RetireEncodedPose {
                    encoded_frame_id,
                    release_gpu: true,
                }
            } else {
                PoseFastPathEffect::ReleaseGpuBindings
            }
        }
        PoseFastPathEvent::CommittedFull => {
            *state = PoseFastPathState::Full;
            PoseFastPathEffect::None
        }
    }
}

fn validate_pose_input(
    armed: &ArmedPoseLayer,
    input: &PoseFrameInput,
) -> Result<(), PoseRejectReason> {
    if input.sample.id != armed.layer_id
        || input.sample.generation != armed.layer_generation
        || input.sample.content_id != Some(armed.content_key.0)
        || input.scene_gen < armed.scene_gen
        || input.surface_gen != armed.surface_gen
        || input.device_gen != armed.device_gen
    {
        return Err(PoseRejectReason::GenerationMismatch);
    }
    let scale = sanitize_scale(input.dpi_scale);
    if input.viewport != armed.viewport || scale.to_bits() != armed.dpi_scale.to_bits() {
        return Err(PoseRejectReason::ViewportOrDpiChanged);
    }
    if input.atlas_epoch != armed.atlas_epoch || input.binding_epoch != armed.binding_epoch {
        return Err(PoseRejectReason::AtlasOrBindingChanged);
    }
    if input.sample.compositing != CompositingMode::Direct {
        return Err(PoseRejectReason::NonDirectCompositing);
    }
    if !input.sample.is_visible() {
        return Err(PoseRejectReason::EmptyOrClippedOut);
    }
    if armed.painted_coverage.fixed_viewport_box
        && (input.sample.snapped_translation.x != 0.0 || input.sample.snapped_translation.y != 0.0)
    {
        return Err(PoseRejectReason::NonDirectCompositing);
    }
    armed
        .painted_coverage
        .validate_direct_pose(armed.retained_len as usize)?;
    if let Some(populated) = input.sample.populated_scroll {
        let vp_size = input.sample.local_bounds.size();
        if !populated.contains_offset(input.sample.snapped_scroll_offset, vp_size)
            || !armed
                .painted_coverage
                .covers_scroll_offset(input.sample.snapped_scroll_offset, vp_size)
        {
            return Err(PoseRejectReason::OutsidePaintedCoverage);
        }
    }
    armed.validate_virtual_sample(input)?;
    Ok(())
}
