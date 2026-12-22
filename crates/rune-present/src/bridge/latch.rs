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
use rune_paint::Instance;

use super::PresentBridge;
#[cfg(any(feature = "retained-layers", test))]
use crate::geom::PresentRect;
#[cfg(any(feature = "retained-layers", test))]
use crate::types::RetainedLayerId;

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
}
