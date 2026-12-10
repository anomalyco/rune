//! Exact rejection reasons and separate 16-byte content vs bounded scroll-chrome payload
//! telemetry for the GPU pose-only retained scroll fast path.

use super::POSE_PROJECTION_UNIFORM_BYTES;
use super::chrome::PoseSubmit;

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
///
/// Content projection uniform writes (`16 B` each in `pose_only_bytes_written`) and bounded
/// scroll-chrome instance writes (`128 B` per changed quad in `pose_chrome_bytes_written`) are
/// tracked separately.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoseTelemetry {
    /// Total wheel frames evaluated against the pose-only fast path.
    pub wheel_frames_total: u64,
    /// Total frames admitted and submitted through the GPU pose-only path.
    pub pose_only_frames: u64,
    /// Total 16-byte GPU pose projection uniform writes recorded for admitted frames.
    pub pose_only_16b_writes: u64,
    /// Total payload bytes written for 16-byte pose projection uniforms (`pose_only_16b_writes * 16`).
    pub pose_only_bytes_written: u64,
    /// Total admitted pose-only frames carrying a certified declarative scroll-chrome binding.
    pub pose_chrome_frames: u64,
    /// Total changed 128-byte scroll-chrome quad writes recorded on admitted pose-only frames.
    pub pose_chrome_quad_writes: u64,
    /// Total payload bytes written for scroll-chrome patches (`pose_chrome_quad_writes * 128`).
    pub pose_chrome_bytes_written: u64,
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
        self.record_admitted_submit(
            PoseSubmit {
                wrote_projection: wrote_uniform,
                chrome_quads_written: 0,
                chrome_bytes_written: 0,
            },
            false,
        );
    }

    #[inline]
    pub fn record_admitted_submit(&mut self, submit: PoseSubmit, has_chrome: bool) {
        self.pose_only_frames = self.pose_only_frames.saturating_add(1);
        if submit.wrote_projection {
            self.pose_only_16b_writes = self.pose_only_16b_writes.saturating_add(1);
            self.pose_only_bytes_written = self
                .pose_only_bytes_written
                .saturating_add(POSE_PROJECTION_UNIFORM_BYTES);
        }
        if has_chrome {
            self.pose_chrome_frames = self.pose_chrome_frames.saturating_add(1);
        }
        if submit.chrome_quads_written > 0 {
            self.pose_chrome_quad_writes = self
                .pose_chrome_quad_writes
                .saturating_add(submit.chrome_quads_written as u64);
            self.pose_chrome_bytes_written = self
                .pose_chrome_bytes_written
                .saturating_add(submit.chrome_bytes_written);
        }
    }

    /// Combined content projection (`16 B`) plus bounded chrome (`128 B * quads`) payload bytes.
    #[inline]
    pub const fn total_pose_payload_bytes(&self) -> u64 {
        self.pose_only_bytes_written
            .saturating_add(self.pose_chrome_bytes_written)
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
