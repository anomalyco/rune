//! Phase 1 GPU pose-only retained scroll fast path: explicit state machine, painted coverage
//! provenance, immutable [`PosePlan`] descriptor, bounded declarative scroll-chrome patches, and
//! admission/rejection telemetry.

pub mod chrome;
mod scroll_fade;
mod step;
mod telemetry;

use rune_motion::{NodeId, Vec2};
use rune_paint::{Instance, Kind};

pub use chrome::{
    ArmedScrollChrome, EvaluatedScrollChrome, POSE_CHROME_QUAD_BYTES, POSE_MAX_CHROME_QUADS,
    PoseChromeQuad, PoseSubmit, VerticalNativeChromeSpec,
};
pub use scroll_fade::{
    POSE_MAX_FADE_QUADS, RetainedScrollFadeEdge, RetainedScrollFadeSpec, ScrollFadeCapture,
    ZERO_FADE_QUADS, evaluate_plan_fade,
};
pub use step::step_pose_fast_path;
pub use telemetry::{PoseDirtySubreason, PoseNoArmedReason, PoseRejectReason, PoseTelemetry};

use crate::composite::sample_translation_px;
use crate::content::{LayerContentKey, RetainedLayerContent};
use crate::frame::LayerSample;
use crate::geom::{PopulatedRange, PresentRect};
use crate::types::{
    DeviceGeneration, FrameId, RetainedLayerId, SceneGeneration, SurfaceGeneration,
    TargetGeneration, sanitize_scale,
};
use crate::virtual_window::{ScrollThresholdBounds, VirtualWindowCertificate};

/// Phase 1 resource bound: at most one armed retained pose layer per window.
pub const POSE_MAX_ARMED_LAYERS: usize = 1;

/// Phase 1 resource bound: maximum retained GPU instances admitted into one armed pose range
/// (`65,536 * 128 B = 8 MiB`). Larger subtrees fall back cleanly to the full path.
pub const POSE_MAX_RETAINED_INSTANCES: usize = 65_536;

/// Maximum inline strictly-clamped stationary `.sticky_top` subtrees certified inside one armed
/// retained pose layer (zero heap allocation). Layers exceeding this cap fail closed to full paint.
pub const POSE_MAX_STATIONARY_SPANS: usize = 4;

/// Returns `true` when `count <= POSE_MAX_STATIONARY_SPANS` and every span `[s, e)` in
/// `spans[..count]` is non-empty, sorted ascending, non-overlapping, and wholly inside
/// `bound_start..=bound_end`.
#[inline]
pub fn stationary_spans_valid(
    spans: &[[u32; 2]; POSE_MAX_STATIONARY_SPANS],
    count: u8,
    bound_start: u32,
    bound_end: u32,
) -> bool {
    let n = count as usize;
    if n > POSE_MAX_STATIONARY_SPANS || bound_start > bound_end {
        return false;
    }
    let mut prev = bound_start;
    for &[s, e] in &spans[..n] {
        if s < prev || e <= s || e > bound_end {
            return false;
        }
        prev = e;
    }
    true
}

/// Returns `true` when `idx` falls inside any active span `[s, e)` of `spans[..count]`.
#[inline]
pub fn index_in_stationary_spans(
    spans: &[[u32; 2]; POSE_MAX_STATIONARY_SPANS],
    count: u8,
    idx: u32,
) -> bool {
    let n = (count as usize).min(POSE_MAX_STATIONARY_SPANS);
    let mut i = 0;
    while i < n {
        let [s, e] = spans[i];
        if (s..e).contains(&idx) {
            return true;
        }
        i += 1;
    }
    false
}

/// Inline stationary-subtree target index spans (wheel/help/overlay) and sticky root node IDs
/// carried on [`RetainedLayerContent`] (zero heap allocation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StationaryTargetSpans {
    pub count: u8,
    pub nodes: [NodeId; POSE_MAX_STATIONARY_SPANS],
    /// Exact vertical scroll offset (`y_stick`) where each clamped `.sticky_top` node begins
    /// sticking, stored as `f32` bits to preserve `Eq` while keeping `PoseOnly` `scroll.stuck`
    /// updates `(sample.snapped_scroll_offset.y - y_stick).max(0.0)` free of fractional
    /// capture residuals.
    pub y_stick_bits: [u32; POSE_MAX_STATIONARY_SPANS],
    pub wheel: [[u32; 2]; POSE_MAX_STATIONARY_SPANS],
    pub help: [[u32; 2]; POSE_MAX_STATIONARY_SPANS],
    pub overlay: [[u32; 2]; POSE_MAX_STATIONARY_SPANS],
}

impl StationaryTargetSpans {
    pub const EMPTY: Self = Self {
        count: 0,
        nodes: [NodeId(0); POSE_MAX_STATIONARY_SPANS],
        y_stick_bits: [0; POSE_MAX_STATIONARY_SPANS],
        wheel: [[0; 2]; POSE_MAX_STATIONARY_SPANS],
        help: [[0; 2]; POSE_MAX_STATIONARY_SPANS],
        overlay: [[0; 2]; POSE_MAX_STATIONARY_SPANS],
    };

    #[inline]
    pub const fn y_stick(&self, idx: usize) -> f32 {
        if idx < POSE_MAX_STATIONARY_SPANS {
            f32::from_bits(self.y_stick_bits[idx])
        } else {
            0.0
        }
    }

    #[inline]
    pub fn contains_node(&self, id: NodeId) -> bool {
        let n = (self.count as usize).min(POSE_MAX_STATIONARY_SPANS);
        self.nodes[..n].contains(&id)
    }

    #[inline]
    pub fn contains_wheel(&self, idx: u32) -> bool {
        index_in_stationary_spans(&self.wheel, self.count, idx)
    }

    #[inline]
    pub fn contains_help(&self, idx: u32) -> bool {
        index_in_stationary_spans(&self.help, self.count, idx)
    }

    #[inline]
    pub fn contains_overlay(&self, idx: u32) -> bool {
        index_in_stationary_spans(&self.overlay, self.count, idx)
    }
}

impl Default for StationaryTargetSpans {
    #[inline]
    fn default() -> Self {
        Self::EMPTY
    }
}

/// In-flight stationary (`StickyTopPhase::Clamped`) subtree brackets recorded during an active
/// retained-layer capture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StationaryCapture {
    /// Currently open stationary sticky root:
    /// `[node_index, inst_abs, hit_abs, wheel_abs, help_abs, overlay_abs]`.
    pub active: Option<[usize; 6]>,
    pub count: u8,
    pub nodes: [usize; POSE_MAX_STATIONARY_SPANS],
    pub inst_spans: [[u32; 2]; POSE_MAX_STATIONARY_SPANS],
    pub hit_spans: [[u32; 2]; POSE_MAX_STATIONARY_SPANS],
    pub wheel_spans: [[u32; 2]; POSE_MAX_STATIONARY_SPANS],
    pub help_spans: [[u32; 2]; POSE_MAX_STATIONARY_SPANS],
    pub overlay_spans: [[u32; 2]; POSE_MAX_STATIONARY_SPANS],
}

impl StationaryCapture {
    #[inline]
    pub fn contains_hit(&self, idx: u32) -> bool {
        index_in_stationary_spans(&self.hit_spans, self.count, idx)
    }

    #[inline]
    pub fn contains_wheel(&self, idx: u32) -> bool {
        index_in_stationary_spans(&self.wheel_spans, self.count, idx)
    }

    #[inline]
    pub fn contains_help(&self, idx: u32) -> bool {
        index_in_stationary_spans(&self.help_spans, self.count, idx)
    }

    #[inline]
    pub fn contains_overlay(&self, idx: u32) -> bool {
        index_in_stationary_spans(&self.overlay_spans, self.count, idx)
    }
}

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
    /// descendant virtual list, a cached raster scope, a focused text input/caret, an uncertified
    /// scrollbar, or an external anchored overlay/popover targeting the scrolled subtree.
    pub has_pose_blocking_descendants: bool,
    /// Provenance of the outer clip removed at capture.
    pub clip_provenance: ClipProvenance,
    /// Bitmask of active scrolling axes (`POSE_AXIS_X`, `POSE_AXIS_Y`) whose full viewport extent
    /// must fit inside [`Self::painted_interval`].
    pub scroll_axes_mask: u8,
    /// `true` when the scroll viewport's own stationary box (background, border, shadows) and root
    /// wheel/hit targets remained in the fixed non-posed prefix `0..prefix_end`.
    pub fixed_viewport_box: bool,
    /// Certified logical `f64` vertical scroll-offset interval preserving detached `stick_bottom`
    /// and root scroll-threshold observers for both virtual and non-virtual viewports.
    pub threshold_bounds: ScrollThresholdBounds,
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
            threshold_bounds: ScrollThresholdBounds::UNCONSTRAINED,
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

    /// Attaches certified logical `f64` vertical scroll-threshold bounds.
    #[inline]
    pub const fn with_threshold_bounds(mut self, threshold_bounds: ScrollThresholdBounds) -> Self {
        self.threshold_bounds = threshold_bounds;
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

/// Immutable metadata describing one armed direct source-over retained layer uploaded into the
/// window's GPU instance buffer at `[prefix_end .. prefix_end + retained_len)`.
#[derive(Clone, Debug, PartialEq)]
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
    pub scroll_chrome: Option<ArmedScrollChrome>,
    /// Optional certified root 1D vertical `.scroll_fade(...)` scrim spec (`0` or `2` fixed GPU slots).
    pub scroll_fade: Option<RetainedScrollFadeSpec>,
    /// Number of active stationary sub-spans in [`Self::stationary_spans`].
    pub stationary_span_count: u8,
    /// Absolute instance-buffer sub-spans `[start, end)` inside `prefix_end..prefix_end + retained_len`.
    pub stationary_spans: [[u32; 2]; POSE_MAX_STATIONARY_SPANS],
    pub atlas_epoch: u64,
    pub binding_epoch: u64,
    pub last_frame_id: FrameId,
    pub last_scroll_offset: Vec2,
    pub last_translation: Vec2,
}

impl ArmedPoseLayer {
    /// Number of fixed GPU fade-scrim slots reserved right after `retained` (`0` or `2`).
    #[inline]
    pub const fn fade_count(&self) -> u8 {
        if self.scroll_fade.is_some() { POSE_MAX_FADE_QUADS as u8 } else { 0 }
    }
}

/// Validated, zero-allocation GPU draw plan for one pose-only window frame (`[prefix, retained, fade, suffix]`).
#[derive(Clone, Copy, Debug)]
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
    /// Number of active chrome patches in [`Self::chrome`] (`0..=POSE_MAX_CHROME_QUADS`).
    pub chrome_count: u8,
    /// Inline bounded scroll-chrome patches outside `retained_start..fade_end()` (zero alloc).
    pub chrome: [PoseChromeQuad; POSE_MAX_CHROME_QUADS],
    /// Number of active stationary sub-spans in [`Self::stationary_spans`] (`0..=POSE_MAX_STATIONARY_SPANS`).
    pub stationary_span_count: u8,
    /// Ordered, non-overlapping absolute instance-buffer sub-spans `[start, end)` inside
    /// `retained_start..retained_end` drawn with identity projection (`PoseBindMode::Normal`).
    pub stationary_spans: [[u32; 2]; POSE_MAX_STATIONARY_SPANS],
    /// Number of fixed stationary fade-scrim slots reserved at `retained_end..fade_end()` (`0` or `2`).
    pub fade_count: u8,
    /// Evaluated stationary `[top_scrim, bottom_scrim]` instances (`Instance::zeroed()` when inactive).
    pub fade_quads: [Instance; POSE_MAX_FADE_QUADS],
    /// Top device-pixel row of `rows_scissor_px` used for scrolling rows and scrims when `fade_count > 0`.
    pub rows_scissor_top_px: u32,
}

impl PartialEq for PosePlan {
    fn eq(&self, other: &Self) -> bool {
        self.encoded_frame_id == other.encoded_frame_id
            && self.layer_id == other.layer_id
            && self.content_key == other.content_key
            && self.prefix_end == other.prefix_end
            && self.retained_start == other.retained_start
            && self.retained_end == other.retained_end
            && self.total_instances == other.total_instances
            && self.projection == other.projection
            && self.scissor_px == other.scissor_px
            && self.chrome_count == other.chrome_count
            && self.chrome == other.chrome
            && self.stationary_span_count == other.stationary_span_count
            && self.stationary_spans == other.stationary_spans
            && self.fade_count == other.fade_count
            && bytemuck::bytes_of(&self.fade_quads) == bytemuck::bytes_of(&other.fade_quads)
            && self.rows_scissor_top_px == other.rows_scissor_top_px
    }
}

impl PosePlan {
    /// Zero-initialized [`Self::fade_quads`] array for plans with `fade_count == 0`.
    pub const ZERO_FADE_QUADS: [Instance; POSE_MAX_FADE_QUADS] = ZERO_FADE_QUADS;

    /// Active stationary fade-scrim slice at `retained_end..fade_end()` (`&[]` when `fade_count == 0`).
    #[inline]
    pub fn fade_quads(&self) -> &[Instance] {
        &self.fade_quads[..(self.fade_count as usize).min(POSE_MAX_FADE_QUADS)]
    }

    /// Exclusive end index of the fade-scrim range (also the start index of the static suffix).
    #[inline]
    pub const fn fade_end(&self) -> u32 {
        self.retained_end.saturating_add(self.fade_count as u32)
    }

    /// Returns `true` when `fade_count` is `0` or `POSE_MAX_FADE_QUADS`, `retained_end..fade_end()`
    /// fits inside `total_instances`, and `rows_scissor_top_px` lies within `scissor_px`.
    #[inline]
    pub const fn has_valid_fade_quads(&self) -> bool {
        if self.fade_count == 0 {
            return true;
        }
        if self.fade_count as usize != POSE_MAX_FADE_QUADS {
            return false;
        }
        let Some(fade_end) = self.retained_end.checked_add(self.fade_count as u32) else {
            return false;
        };
        let sy = self.scissor_px[1];
        let sy1 = sy.saturating_add(self.scissor_px[3]);
        fade_end <= self.total_instances
            && self.rows_scissor_top_px >= sy
            && self.rows_scissor_top_px <= sy1
    }
    /// Active scroll-chrome quad patches for this frame (`&[]` when no chrome is attached).
    #[inline]
    pub fn chrome_quads(&self) -> &[PoseChromeQuad] {
        &self.chrome[..(self.chrome_count as usize).min(POSE_MAX_CHROME_QUADS)]
    }

    /// Active stationary sub-spans inside `retained_start..retained_end` (`&[]` when none).
    #[inline]
    pub fn stationary_spans(&self) -> &[[u32; 2]] {
        &self.stationary_spans[..(self.stationary_span_count as usize).min(POSE_MAX_STATIONARY_SPANS)]
    }

    /// Returns `true` when [`Self::stationary_spans`] is bounded, non-empty per entry, sorted,
    /// non-overlapping, and wholly contained inside `retained_start..retained_end`.
    #[inline]
    pub fn has_valid_stationary_spans(&self) -> bool {
        stationary_spans_valid(
            &self.stationary_spans,
            self.stationary_span_count,
            self.retained_start,
            self.retained_end,
        )
    }
}

/// Explicit lifecycle state machine for the Phase 1 GPU pose-only fast path.
#[derive(Clone, Debug, Default, PartialEq)]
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

    /// Returns a mutable reference to the armed layer metadata when currently `Armed`.
    #[inline]
    pub fn armed_mut(&mut self) -> Option<&mut ArmedPoseLayer> {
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
#[derive(Clone, Debug, PartialEq)]
pub enum PoseFastPathEvent {
    /// Arm one validated direct source-over retained layer after a full commit.
    Arm(ArmedPoseLayer),
    /// Validate one latched [`PresentedFrame`] sample and enter `PosePending` with a [`PosePlan`].
    BeginPose(PoseFrameInput),
    /// GPU command buffer encoding and queue submission succeeded for `encoded_frame_id`.
    SubmitSucceeded { encoded_frame_id: FrameId },
    /// GPU submission succeeded with explicit renderer payload stats (`PoseSubmit`).
    SubmitSucceededWithStats {
        encoded_frame_id: FrameId,
        submit: PoseSubmit,
    },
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
    /// Write the 16 B projection uniform (+ bounded chrome patches) and draw `[prefix, posed_retained, suffix]`.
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
        ((dx_pt * s + 0.5).floor(), (dy_pt * s + 0.5).floor())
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
