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

    /// All [`PoseRejectReason`] variants in discriminant order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::NoArmedLayer,
        Self::MultipleRetainedLayers,
        Self::NonDirectCompositing,
        Self::OutsidePaintedCoverage,
        Self::AmbiguousOuterClip,
        Self::FractionalOuterClip,
        Self::EnclosingLayer,
        Self::InnerLayersOrEffects,
        Self::ResourceBudgetExceeded,
        Self::UnrelatedDirtyOrCommit,
        Self::ScrollChainHandoff,
        Self::UnsupportedSubtree,
        Self::GenerationMismatch,
        Self::ViewportOrDpiChanged,
        Self::AtlasOrBindingChanged,
        Self::CompositorOrEffectPass,
        Self::PostCompositeOverlay,
        Self::SurfaceOrDeviceLost,
        Self::SubmitFailed,
        Self::EmptyOrClippedOut,
        Self::DragOrResizeActive,
        Self::WheelHandlerOrModifier,
    ];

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

/// Granular sub-reason explaining why [`PoseRejectReason::NoArmedLayer`] occurred.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PoseNoArmedReason {
    NotCaptured = 0,
    NotScrollable = 1,
    NoDirectSurface = 2,
    NotYetCommitted = 3,
    Invalidated = 4,
    Reconciling = 5,
    Disabled = 6,
    Other = 7,
}

impl PoseNoArmedReason {
    /// Total number of distinct [`PoseNoArmedReason`] variants.
    pub const COUNT: usize = 8;

    /// All [`PoseNoArmedReason`] variants in discriminant order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::NotCaptured,
        Self::NotScrollable,
        Self::NoDirectSurface,
        Self::NotYetCommitted,
        Self::Invalidated,
        Self::Reconciling,
        Self::Disabled,
        Self::Other,
    ];

    /// Stable snake_case identifier for diagnostics and telemetry exports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotCaptured => "not_captured",
            Self::NotScrollable => "not_scrollable",
            Self::NoDirectSurface => "no_direct_surface",
            Self::NotYetCommitted => "not_yet_committed",
            Self::Invalidated => "invalidated",
            Self::Reconciling => "reconciling",
            Self::Disabled => "disabled",
            Self::Other => "other",
        }
    }
}

/// Granular sub-reason explaining why [`PoseRejectReason::UnrelatedDirtyOrCommit`] occurred.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PoseDirtySubreason {
    ViewDirty = 0,
    LayoutDirty = 1,
    StyleOrPaintDirty = 2,
    TextOrCaretDirty = 3,
    ImageOrAtlasDirty = 4,
    AnimationActive = 5,
    InputOrFocusDirty = 6,
    HoverOrCursorDirty = 7,
    VirtualWindowShift = 8,
    OverlayOrPopupDirty = 9,
    Other = 10,
}

impl PoseDirtySubreason {
    /// Total number of distinct [`PoseDirtySubreason`] variants.
    pub const COUNT: usize = 11;

    /// All [`PoseDirtySubreason`] variants in discriminant order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::ViewDirty,
        Self::LayoutDirty,
        Self::StyleOrPaintDirty,
        Self::TextOrCaretDirty,
        Self::ImageOrAtlasDirty,
        Self::AnimationActive,
        Self::InputOrFocusDirty,
        Self::HoverOrCursorDirty,
        Self::VirtualWindowShift,
        Self::OverlayOrPopupDirty,
        Self::Other,
    ];

    /// Stable snake_case identifier for diagnostics and telemetry exports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ViewDirty => "view_dirty",
            Self::LayoutDirty => "layout_dirty",
            Self::StyleOrPaintDirty => "style_or_paint_dirty",
            Self::TextOrCaretDirty => "text_or_caret_dirty",
            Self::ImageOrAtlasDirty => "image_or_atlas_dirty",
            Self::AnimationActive => "animation_active",
            Self::InputOrFocusDirty => "input_or_focus_dirty",
            Self::HoverOrCursorDirty => "hover_or_cursor_dirty",
            Self::VirtualWindowShift => "virtual_window_shift",
            Self::OverlayOrPopupDirty => "overlay_or_popup_dirty",
            Self::Other => "other",
        }
    }
}

/// Admission and exact rejection-reason counters for the GPU pose-only retained scroll fast path.
///
/// Content projection uniform writes (`16 B` each in `pose_only_bytes_written`) and bounded
/// scroll-chrome instance writes (`128 B` per changed quad in `pose_chrome_bytes_written`) are
/// tracked separately.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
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
    /// Granular sub-reason counters for `NoArmedLayer`, indexed by `PoseNoArmedReason as usize`.
    pub no_armed_subreasons: [u64; PoseNoArmedReason::COUNT],
    /// Granular sub-reason counters for `UnrelatedDirtyOrCommit`, indexed by `PoseDirtySubreason as usize`.
    pub dirty_subreasons: [u64; PoseDirtySubreason::COUNT],
    /// Bitmask of active animation source categories that blocked pose-only admission.
    pub blocking_anim_sources_mask: u16,
    /// Total retained pose layers successfully armed after a full commit.
    pub arms_committed: u64,
    /// Total wheel or pose attempts suppressed because they yielded zero net movement.
    pub zero_yield_suppressions: u64,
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
    pub fn record_no_armed_subreason(&mut self, reason: PoseNoArmedReason) {
        let idx = reason as usize;
        self.no_armed_subreasons[idx] = self.no_armed_subreasons[idx].saturating_add(1);
    }

    #[inline]
    pub fn record_dirty_subreason(&mut self, reason: PoseDirtySubreason) {
        let idx = reason as usize;
        self.dirty_subreasons[idx] = self.dirty_subreasons[idx].saturating_add(1);
    }

    #[inline]
    pub fn record_blocking_anim_sources(&mut self, mask: u16) {
        self.blocking_anim_sources_mask |= mask;
    }

    #[inline]
    pub fn record_arm_committed(&mut self) {
        self.arms_committed = self.arms_committed.saturating_add(1);
    }

    #[inline]
    pub fn record_zero_yield_suppression(&mut self) {
        self.zero_yield_suppressions = self.zero_yield_suppressions.saturating_add(1);
    }

    /// Saturatingly folds supplemental runtime arm-commit and sub-reason counters from `other`
    /// into `self` without double-counting core frame or rejection totals.
    #[inline]
    pub fn merge_subcounters(&mut self, other: &Self) {
        self.arms_committed = self.arms_committed.saturating_add(other.arms_committed);
        self.zero_yield_suppressions = self
            .zero_yield_suppressions
            .saturating_add(other.zero_yield_suppressions);
        self.blocking_anim_sources_mask |= other.blocking_anim_sources_mask;
        let mut i = 0;
        while i < PoseNoArmedReason::COUNT {
            self.no_armed_subreasons[i] =
                self.no_armed_subreasons[i].saturating_add(other.no_armed_subreasons[i]);
            i += 1;
        }
        let mut i = 0;
        while i < PoseDirtySubreason::COUNT {
            self.dirty_subreasons[i] =
                self.dirty_subreasons[i].saturating_add(other.dirty_subreasons[i]);
            i += 1;
        }
    }

    #[inline]
    pub const fn rejection_count(&self, reason: PoseRejectReason) -> u64 {
        self.rejections[reason as usize]
    }

    #[inline]
    pub const fn no_armed_subreason_count(&self, reason: PoseNoArmedReason) -> u64 {
        self.no_armed_subreasons[reason as usize]
    }

    #[inline]
    pub const fn dirty_subreason_count(&self, reason: PoseDirtySubreason) -> u64 {
        self.dirty_subreasons[reason as usize]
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

    /// Returns `true` when every cumulative counter is monotonically non-decreasing from `prev`.
    #[inline]
    pub const fn is_monotonic_from(&self, prev: &Self) -> bool {
        if self.wheel_frames_total < prev.wheel_frames_total
            || self.pose_only_frames < prev.pose_only_frames
            || self.pose_only_16b_writes < prev.pose_only_16b_writes
            || self.pose_only_bytes_written < prev.pose_only_bytes_written
            || self.pose_chrome_frames < prev.pose_chrome_frames
            || self.pose_chrome_quad_writes < prev.pose_chrome_quad_writes
            || self.pose_chrome_bytes_written < prev.pose_chrome_bytes_written
            || self.rejected_total < prev.rejected_total
            || self.arms_committed < prev.arms_committed
            || self.zero_yield_suppressions < prev.zero_yield_suppressions
        {
            return false;
        }
        let mut i = 0;
        while i < PoseRejectReason::COUNT {
            if self.rejections[i] < prev.rejections[i] {
                return false;
            }
            i += 1;
        }
        let mut i = 0;
        while i < PoseNoArmedReason::COUNT {
            if self.no_armed_subreasons[i] < prev.no_armed_subreasons[i] {
                return false;
            }
            i += 1;
        }
        let mut i = 0;
        while i < PoseDirtySubreason::COUNT {
            if self.dirty_subreasons[i] < prev.dirty_subreasons[i] {
                return false;
            }
            i += 1;
        }
        true
    }

    /// Computes `self - baseline` across all cumulative counters when monotonic, preserving
    /// `self.blocking_anim_sources_mask`.
    #[inline]
    pub const fn checked_delta_since(&self, baseline: &Self) -> Option<Self> {
        if !self.is_monotonic_from(baseline) {
            return None;
        }
        let mut rejections = [0u64; PoseRejectReason::COUNT];
        let mut i = 0;
        while i < PoseRejectReason::COUNT {
            rejections[i] = self.rejections[i] - baseline.rejections[i];
            i += 1;
        }
        let mut no_armed_subreasons = [0u64; PoseNoArmedReason::COUNT];
        let mut i = 0;
        while i < PoseNoArmedReason::COUNT {
            no_armed_subreasons[i] = self.no_armed_subreasons[i] - baseline.no_armed_subreasons[i];
            i += 1;
        }
        let mut dirty_subreasons = [0u64; PoseDirtySubreason::COUNT];
        let mut i = 0;
        while i < PoseDirtySubreason::COUNT {
            dirty_subreasons[i] = self.dirty_subreasons[i] - baseline.dirty_subreasons[i];
            i += 1;
        }
        Some(Self {
            wheel_frames_total: self.wheel_frames_total - baseline.wheel_frames_total,
            pose_only_frames: self.pose_only_frames - baseline.pose_only_frames,
            pose_only_16b_writes: self.pose_only_16b_writes - baseline.pose_only_16b_writes,
            pose_only_bytes_written: self.pose_only_bytes_written - baseline.pose_only_bytes_written,
            pose_chrome_frames: self.pose_chrome_frames - baseline.pose_chrome_frames,
            pose_chrome_quad_writes: self.pose_chrome_quad_writes - baseline.pose_chrome_quad_writes,
            pose_chrome_bytes_written: self.pose_chrome_bytes_written
                - baseline.pose_chrome_bytes_written,
            rejected_total: self.rejected_total - baseline.rejected_total,
            rejections,
            no_armed_subreasons,
            dirty_subreasons,
            blocking_anim_sources_mask: self.blocking_anim_sources_mask,
            arms_committed: self.arms_committed - baseline.arms_committed,
            zero_yield_suppressions: self.zero_yield_suppressions - baseline.zero_yield_suppressions,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arms_committed_no_armed_subreasons_and_merge_subcounters_stay_monotonic() {
        let mut base = PoseTelemetry::default();
        base.record_wheel_frame();
        base.record_rejected(PoseRejectReason::NoArmedLayer);

        let mut extra = PoseTelemetry::default();
        extra.record_arm_committed();
        extra.record_arm_committed();
        extra.record_no_armed_subreason(PoseNoArmedReason::NotCaptured);
        extra.record_no_armed_subreason(PoseNoArmedReason::NotYetCommitted);
        extra.record_no_armed_subreason(PoseNoArmedReason::NotYetCommitted);

        let before = base;
        base.merge_subcounters(&extra);
        assert_eq!(base.arms_committed, 2);
        assert_eq!(
            base.no_armed_subreason_count(PoseNoArmedReason::NotCaptured),
            1
        );
        assert_eq!(
            base.no_armed_subreason_count(PoseNoArmedReason::NotYetCommitted),
            2
        );
        assert_eq!(base.rejected_total, 1, "merge_subcounters must not double-count rejections");
        assert!(base.is_monotonic_from(&before));
        let delta = base.checked_delta_since(&before).expect("monotonic delta");
        assert_eq!(delta.arms_committed, 2);
        assert_eq!(
            delta.no_armed_subreason_count(PoseNoArmedReason::NotYetCommitted),
            2
        );
    }
}
