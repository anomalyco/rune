//! `#[inline]` latch-guarded entry points for [`PresentBridge`] construction, drop, and core/pose
//! methods (matching `rune-image`'s `atlas/latch.rs` and `rune`'s `runtime/paint/retained/latch.rs`).
//!
//! Because `PresentBridge` can only be constructed through [`PresentBridge::new`] (which latches
//! `RETAINED_LAYER`) or [`PresentBridge::new_latched`] (for callers already behind an active
//! `RETAINED_LAYER` latch), no `PresentBridge` instance exists while [`used`] is `false`. When a
//! binary never marks `RETAINED_LAYER`, Thin LTO folds each guard to its empty/no-op fast path and
//! dead-strips the `#[cold] #[inline(never)]` `*_cold` bodies and downstream presenter code without
//! feature flags.

#[cfg(any(feature = "retained-layers", test))]
use rune_core::time::Instant;
#[cfg(any(feature = "retained-layers", test))]
use rune_motion::Vec2;
#[cfg(any(feature = "retained-layers", test))]
use rune_paint::Instance;

use super::PresentBridge;
#[cfg(any(feature = "retained-layers", test))]
use crate::geom::PresentRect;
use crate::pose::PoseFastPathState;
#[cfg(any(feature = "retained-layers", test))]
use crate::pose::{ArmedPoseLayer, PoseFastPathEffect, PosePlan, PoseRejectReason, PoseSubmit};
#[cfg(any(feature = "retained-layers", test))]
use crate::types::{FrameId, RetainedLayerId};

pub(super) static FULL_POSE_STATE: PoseFastPathState = PoseFastPathState::Full;

impl PresentBridge {
    /// Whether this build compiles the full retained-layer [`PresentBridge`] implementation
    /// (`feature = "retained-layers"` or `cfg(test)` on `rune-present`) rather than the inert
    /// no-op stub.
    pub const ENABLED: bool = cfg!(any(feature = "retained-layers", test));
}

#[cfg(any(feature = "retained-layers", test))]
#[inline(always)]
pub(super) fn used() -> bool {
    rune_core::render_used::retained_layer_used()
}

#[cfg(not(any(feature = "retained-layers", test)))]
#[inline(always)]
pub(super) const fn used() -> bool {
    false
}

impl Drop for PresentBridge {
    #[inline]
    fn drop(&mut self) {
        #[cfg(any(feature = "retained-layers", test))]
        if used() {
            self.shutdown_cold();
        }
    }
}

#[cfg(any(feature = "retained-layers", test))]
impl PresentBridge {
    /// Creates a new lazy bridge. In headless mode (`virtual_clock == true`), default predicted
    /// scanout lead is `0.0` s so frame-0 hits at the same virtual timestamp resolve immediately
    /// while explicit future `FrameEncoded::presents_at()` targets and newer frames stay rejected.
    ///
    /// Standalone producer entrypoint: latches `RETAINED_LAYER` so direct `rune-present` callers
    /// and tests stay active without calling `mark_retained_layer()` manually. Internal callers
    /// already running under an active `RETAINED_LAYER` latch use [`Self::new_latched`].
    #[inline]
    pub fn new(
        viewport: PresentRect,
        dpi_scale: f32,
        virtual_clock: bool,
        prefer_threaded: bool,
        epoch: Instant,
    ) -> Self {
        rune_core::render_used::mark_retained_layer();
        Self::new_cold(viewport, dpi_scale, virtual_clock, prefer_threaded, epoch)
    }

    /// Non-latching counterpart to [`Self::new`] for internal callers already running under an
    /// active `RETAINED_LAYER` latch, keeping Thin LTO free of a self-referential
    /// `mark_retained_layer()` store inside `retained_layer_used()`-guarded branches.
    #[doc(hidden)]
    #[inline]
    pub fn new_latched(
        viewport: PresentRect,
        dpi_scale: f32,
        virtual_clock: bool,
        prefer_threaded: bool,
        epoch: Instant,
    ) -> Self {
        assert!(
            used(),
            "PresentBridge::new_latched called without mark_retained_layer()"
        );
        Self::new_cold(viewport, dpi_scale, virtual_clock, prefer_threaded, epoch)
    }

    /// Returns `true` when retained presentation is actively animating, dirty/uncomposited,
    /// awaiting a snapshot/base-stream composite, mid-capture, or manually driven.
    #[inline]
    pub fn has_busy_layers(&self) -> bool {
        used() && self.has_busy_layers_cold()
    }

    /// Returns `true` when retained presentation state prevents certifying an `UploadPrefixProof`
    /// over stationary non-retained chrome prefixes, suffixes, or interior clean spans.
    ///
    /// Unlike [`Self::has_busy_layers`], active presenter animation (`is_animating()`) alone does
    /// not invalidate stationary base-stream prefixes, suffixes, or interior clean spans:
    /// `single_retained_sig_for_frame` records moving retained layers with
    /// `stationary_direct = false` so `compute_retained_certified_upload_prefix` leaves the moving
    /// retained slice itself uncertified while still certifying stationary chrome before and after
    /// it, and GPU `PoseOnly` bursts clear the renderer's `shadow_stamp` fail-closed in
    /// `arm_pose_ui` / `disarm_pose`.
    #[inline]
    pub fn has_upload_prefix_blocker(&self) -> bool {
        used() && self.has_upload_prefix_blocker_cold()
    }

    /// Returns `true` when GPU-only `PoseOnly` presentation or scroll-chrome sync mutated
    /// `base_instances` or advanced `last_composited_frame_id` without updating CPU `instances`.
    #[inline]
    pub fn has_pose_diverged_baseline(&self) -> bool {
        used() && self.pose_baseline_diverged
    }

    /// Clears `pose_baseline_diverged` once a matching full CPU-composited frame is submitted.
    #[inline]
    pub fn clear_pose_diverged_baseline(&mut self, submitted_len: usize) {
        if used()
            && self.pose_baseline_diverged
            && !self.manual_active
            && self.open_capture.is_none()
            && !self.needs_snapshot
            && !self.has_uncomposited_frame_cold()
            && if self.has_base_stream {
                self.saved_composited_valid
                    && self
                        .saved_composited_lens
                        .is_some_and(|(inst_len, _, _)| inst_len == submitted_len)
            } else {
                self.contents.is_empty()
            }
        {
            self.pose_baseline_diverged = false;
        }
    }

    /// Returns `true` when `id` was already captured (eligible or fallback) earlier in this build.
    #[inline]
    pub fn has_captured_id(&self, id: RetainedLayerId) -> bool {
        used() && self.has_captured_id_cold(id)
    }

    /// Returns `true` when any host drawable submission is still awaiting scanout confirmation.
    #[inline]
    pub fn has_pending_confirmations(&self) -> bool {
        used() && self.has_pending_confirmations_cold()
    }

    /// Highest `drawable_seq` currently awaiting scanout confirmation, if any.
    #[inline]
    pub fn max_pending_drawable_seq(&self) -> Option<u64> {
        if !used() {
            return None;
        }
        self.max_pending_drawable_seq_cold()
    }

    /// Returns `true` when any live committed retained layer opted into `independent_present`.
    #[inline]
    pub fn has_independent_present_layer(&self) -> bool {
        used() && self.has_independent_present_layer_cold()
    }

    /// Returns `true` when exactly one live retained layer exists and opted into
    /// `independent_present`.
    #[inline]
    pub fn single_layer_wants_independent_present(&self) -> bool {
        used() && self.single_layer_wants_independent_present_cold()
    }

    /// Copies waiting host drawable sequences into `out` (used by Windows DXGI polling).
    #[cfg(target_os = "windows")]
    #[inline]
    pub fn extend_waiting_drawables(&self, out: &mut Vec<u64>) {
        if !used() {
            return;
        }
        self.extend_waiting_drawables_cold(out);
    }

    /// Returns `true` when the presenter has published a newer `PresentedFrame` than the one last
    /// composited into `RuntimeCore::instances`.
    #[inline]
    pub fn has_uncomposited_frame(&self) -> bool {
        used() && self.has_uncomposited_frame_cold()
    }

    /// Restores the non-retained base instance, mark, and overlay-hit streams before
    /// `PaintKeep::keep_swap()` so sibling non-retained subtrees keep exact byte-identical ranges.
    #[inline]
    pub fn begin_paint(
        &mut self,
        instances: &mut Vec<Instance>,
        marks: &mut Vec<u32>,
        overlay_hits: &mut Vec<[f32; 4]>,
    ) {
        if !used() {
            return;
        }
        self.begin_paint_cold(instances, marks, overlay_hits);
    }

    /// Clears per-pass capture scratch before a same-frame fresh fallback paint retry while
    /// preserving `fallback_fresh_ids`.
    #[inline]
    pub fn reset_retry_pass(&mut self) {
        if !used() {
            return;
        }
        self.reset_retry_pass_cold();
    }

    /// Clears saved base stream when no eligible retained layers remain in the frame.
    #[inline]
    pub fn clear_base_stream(&mut self) {
        if !used() {
            return;
        }
        self.clear_base_stream_cold();
    }

    /// Current explicit pose fast-path state (`Full`, `Armed`, `PosePending`, or `Reconcile`).
    #[inline]
    pub fn pose_state(&self) -> &PoseFastPathState {
        if !used() {
            return &FULL_POSE_STATE;
        }
        &self.pose_state
    }

    /// Slides the armed layer's certified [`VirtualWindowCertificate`] `observed_visible_*` range
    /// and `O(1)` bounds in-place after a verified read-only `on_visible_rows` callback.
    #[inline]
    pub fn slide_armed_visible_rows(&mut self, first_vis: usize, end_vis: usize) -> bool {
        used() && self.slide_armed_visible_rows_cold(first_vis, end_vis)
    }

    /// Like [`Self::slide_armed_visible_rows`], anchoring guard bounds against the live raw and
    /// snapped list offsets.
    #[inline]
    pub fn slide_armed_visible_rows_at(
        &mut self,
        first_vis: usize,
        end_vis: usize,
        raw_list_offset: f64,
        snapped_list_offset: f64,
    ) -> bool {
        used()
            && self.slide_armed_visible_rows_at_cold(
                first_vis,
                end_vis,
                raw_list_offset,
                snapped_list_offset,
            )
    }

    /// Returns `true` when an armed layer is ready and either a pose-eligible wheel arrived or the
    /// presenter has a newer uncomposited/animating pose frame ready to draw.
    #[inline]
    pub fn can_take_pose_only_frame(&self) -> bool {
        used() && self.can_take_pose_only_frame_cold()
    }

    /// Transitions the pose state machine into `Armed` once the GPU buffer has been populated with
    /// `[prefix, raw_retained_instances, suffix]`.
    #[inline]
    pub fn commit_armed_pose(&mut self, armed: ArmedPoseLayer) -> PoseFastPathEffect {
        if !used() {
            return PoseFastPathEffect::None;
        }
        self.commit_armed_pose_cold(armed)
    }

    /// Latches exactly one [`PresentedFrame`](crate::frame::PresentedFrame), validates
    /// generations/epochs/coverage, and produces a [`PosePlan`] without splicing any CPU instances.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn try_begin_pose_frame(
        &mut self,
        now_s: f64,
        viewport: PresentRect,
        dpi_scale: f32,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
        overlay_hits: &mut Vec<[f32; 4]>,
    ) -> Result<PosePlan, PoseRejectReason> {
        if !used() {
            return Err(PoseRejectReason::NoArmedLayer);
        }
        self.try_begin_pose_frame_cold(
            now_s,
            viewport,
            dpi_scale,
            target_size_px,
            atlas_epoch,
            binding_epoch,
            overlay_hits,
        )
    }

    /// Marks the pending pose frame `encoded_frame_id` as successfully submitted to the GPU,
    /// returning the state machine from `PosePending` to `Armed` without re-querying latest frame.
    #[inline]
    pub fn note_pose_submit_succeeded(&mut self, encoded_frame_id: FrameId) {
        if !used() {
            return;
        }
        self.note_pose_submit_succeeded_cold(encoded_frame_id);
    }

    /// Like [`Self::note_pose_submit_succeeded`], recording exact GPU chrome vs 16-byte content
    /// payload bytes reported by the renderer.
    #[inline]
    pub fn note_pose_submit_succeeded_with_stats(
        &mut self,
        encoded_frame_id: FrameId,
        submit: PoseSubmit,
    ) {
        if !used() {
            return;
        }
        self.note_pose_submit_succeeded_with_stats_cold(encoded_frame_id, submit);
    }

    /// Retires `encoded_frame_id` when GPU encoding, acquire, or submission failed so the failed
    /// pose frame is never correlated or settled.
    #[inline]
    pub fn note_pose_submit_failed(&mut self, encoded_frame_id: FrameId, reason: PoseRejectReason) {
        if !used() {
            return;
        }
        self.note_pose_submit_failed_cold(encoded_frame_id, reason);
    }

    /// Invalidates any armed or pending GPU pose fast-path state and records `reason`.
    #[inline]
    pub fn invalidate_pose(
        &mut self,
        reason: PoseRejectReason,
        authoritative_offset: Option<Vec2>,
        residual_delta: Vec2,
    ) -> PoseFastPathEffect {
        if !used() {
            return PoseFastPathEffect::None;
        }
        self.invalidate_pose_inner(reason, authoritative_offset, residual_delta, true)
    }

    /// Like [`Self::invalidate_pose`], without incrementing [`Self::consecutive_zero_pose_arms`]
    /// or clearing `lazy_pose_arm` when a transient paced wake (such as a non-mutating 30 Hz
    /// `loop_wake` tick) legitimately preempted an armed frame.
    #[inline]
    pub fn invalidate_pose_transient_wake(
        &mut self,
        reason: PoseRejectReason,
        authoritative_offset: Option<Vec2>,
        residual_delta: Vec2,
    ) -> PoseFastPathEffect {
        if !used() {
            return PoseFastPathEffect::None;
        }
        self.invalidate_pose_inner(reason, authoritative_offset, residual_delta, false)
    }
}
