//! Fixed-numeric cumulative fast-path and rejection counter snapshots delivered via
//! [`super::stage::FrameObservation::FastPaths`].
//!
//! Snapshots carry strictly numeric monotonic totals plus internal producer epoch tags so
//! window-bound observers can compute exact interval deltas, detect renderer recreation, counter
//! resets, gate gaps, or window switches, and omit unavailable GPU upload counters on CPU-only
//! frames without copying payloads into [`super::encoded::FrameEncoded`] or [`super::encoded::FrameCacheCounts`].

mod diagnostics;

pub use diagnostics::{
    PacingFastPathSnapshot, PaintKeepFastPathSnapshot, PaintKeepMissReason, PoseFastPathSnapshot,
    SpatialFastPathSnapshot,
};

/// First cross-boundary dependency that prevented a bounded remount, by category.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CrossBoundaryCounts {
    pub layout_read: u64,
    pub scrollport_state: u64,
    pub exterior_hazard: u64,
    pub interior_hazard: u64,
    pub ancestor_hazard: u64,
    pub overlay_portal: u64,
    pub shadow_check: u64,
}

impl CrossBoundaryCounts {
    const fn is_monotonic_from(&self, prev: &Self) -> bool {
        self.layout_read >= prev.layout_read
            && self.scrollport_state >= prev.scrollport_state
            && self.exterior_hazard >= prev.exterior_hazard
            && self.interior_hazard >= prev.interior_hazard
            && self.ancestor_hazard >= prev.ancestor_hazard
            && self.overlay_portal >= prev.overlay_portal
            && self.shadow_check >= prev.shadow_check
    }

    /// The caller has checked that all counters are monotonic.
    const fn delta_from(&self, baseline: &Self) -> Self {
        Self {
            layout_read: self.layout_read - baseline.layout_read,
            scrollport_state: self.scrollport_state - baseline.scrollport_state,
            exterior_hazard: self.exterior_hazard - baseline.exterior_hazard,
            interior_hazard: self.interior_hazard - baseline.interior_hazard,
            ancestor_hazard: self.ancestor_hazard - baseline.ancestor_hazard,
            overlay_portal: self.overlay_portal - baseline.overlay_portal,
            shadow_check: self.shadow_check - baseline.shadow_check,
        }
    }
}

/// Cumulative per-reason blocker counts for `CommitKind::Remount` commits that fell back from
/// `LayoutBoundary` to a full-root layout solve.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RemountBlockerCounts {
    /// Remounts blocked by `!= 1` virtual-rows plan, `virtual_items`, or sibling/nested virtuals.
    pub multi_or_items: u64,
    /// Remounts blocked by content-sizing windows, unsupported layout engines, or epoch drift.
    pub sizing_or_epoch: u64,
    /// Remounts blocked by horizontal lists, root scrollports, X-scroll, unclipped overflow, or gutters.
    pub scrollport: u64,
    /// Remounts blocked by non-invariant scrollport border-box style, flex grow/shrink, baseline, or grid coupling.
    pub boundary_style: u64,
    /// Remounts blocked by sticky/pinned headers, escaping out-of-flow nodes, anchors, portals, `span_y_of`, or `aspect_fit`.
    pub interior_hazard: u64,
    /// Remounts blocked by layout reads, exterior anchors/`span_y_of`, nested scrolls, active selection/IME/focus, or crossing motion.
    pub cross_boundary: u64,
    /// Breakdown of `cross_boundary`; excluded from the blocker total to avoid counting twice.
    pub cross_boundary_reasons: CrossBoundaryCounts,
    /// Remounts whose speculative subtree solve was rejected before publish and retried at root.
    pub post_check: u64,
}

impl RemountBlockerCounts {
    /// Sum of all seven `LayoutBoundary` blocker categories.
    #[inline]
    pub const fn total(&self) -> u64 {
        self.multi_or_items
            .saturating_add(self.sizing_or_epoch)
            .saturating_add(self.scrollport)
            .saturating_add(self.boundary_style)
            .saturating_add(self.interior_hazard)
            .saturating_add(self.cross_boundary)
            .saturating_add(self.post_check)
    }

    /// Returns `true` when every blocker counter is greater than or equal to `prev`.
    #[inline]
    pub const fn is_monotonic_from(&self, prev: &Self) -> bool {
        self.multi_or_items >= prev.multi_or_items
            && self.sizing_or_epoch >= prev.sizing_or_epoch
            && self.scrollport >= prev.scrollport
            && self.boundary_style >= prev.boundary_style
            && self.interior_hazard >= prev.interior_hazard
            && self.cross_boundary >= prev.cross_boundary
            && self
                .cross_boundary_reasons
                .is_monotonic_from(&prev.cross_boundary_reasons)
            && self.post_check >= prev.post_check
    }

    /// Computes `self - baseline` per blocker when every field is monotonic; returns `None` if
    /// any counter decreased.
    #[inline]
    pub const fn checked_delta_since(&self, baseline: &Self) -> Option<Self> {
        if !self.is_monotonic_from(baseline) {
            return None;
        }
        Some(Self {
            multi_or_items: self.multi_or_items - baseline.multi_or_items,
            sizing_or_epoch: self.sizing_or_epoch - baseline.sizing_or_epoch,
            scrollport: self.scrollport - baseline.scrollport,
            boundary_style: self.boundary_style - baseline.boundary_style,
            interior_hazard: self.interior_hazard - baseline.interior_hazard,
            cross_boundary: self.cross_boundary - baseline.cross_boundary,
            cross_boundary_reasons: self
                .cross_boundary_reasons
                .delta_from(&baseline.cross_boundary_reasons),
            post_check: self.post_check - baseline.post_check,
        })
    }
}

/// Cumulative `LayoutBoundary` remount admission and blocker snapshot for one runtime instance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RemountFastPathSnapshot {
    producer_id: u64,
    /// Cumulative `CommitKind::Remount` commits solved strictly inside an eligible `LayoutBoundary`.
    pub bounded: u64,
    /// Cumulative `CommitKind::Remount` commits blocked from `LayoutBoundary` by category.
    pub blockers: RemountBlockerCounts,
}

impl RemountFastPathSnapshot {
    /// Creates a snapshot tagged with the owning runtime's internal `producer_id`.
    #[inline]
    pub const fn new(producer_id: u64, bounded: u64, blockers: RemountBlockerCounts) -> Self {
        Self {
            producer_id,
            bounded,
            blockers,
        }
    }

    /// Opaque monotonic producer identifier distinguishing independent window runtimes.
    /// Never serialize into exported captures or UI text.
    #[inline]
    pub const fn producer_id(&self) -> u64 {
        self.producer_id
    }

    /// Total blocked `CommitKind::Remount` commits across all seven blocker categories.
    #[inline]
    pub const fn blocked_total(&self) -> u64 {
        self.blockers.total()
    }

    /// Total classified `CommitKind::Remount` commits (`bounded + blockers.total()`).
    #[inline]
    pub const fn classified_total(&self) -> u64 {
        self.bounded.saturating_add(self.blockers.total())
    }

    /// Returns `true` when `self` comes from the same runtime producer as `prev` and no counter
    /// decreased.
    #[inline]
    pub const fn is_monotonic_from(&self, prev: &Self) -> bool {
        self.producer_id == prev.producer_id
            && self.bounded >= prev.bounded
            && self.blockers.is_monotonic_from(&prev.blockers)
    }

    /// Computes `(bounded_delta, blocker_deltas)` against `baseline` when emitted by the same
    /// producer with monotonic counters.
    #[inline]
    pub const fn checked_delta_since(
        &self,
        baseline: &Self,
    ) -> Option<(u64, RemountBlockerCounts)> {
        if self.producer_id != baseline.producer_id || self.bounded < baseline.bounded {
            return None;
        }
        let Some(blockers) = self.blockers.checked_delta_since(&baseline.blockers) else {
            return None;
        };
        Some((self.bounded - baseline.bounded, blockers))
    }
}

/// Cumulative per-reason rejection counters for non-empty GPU upload prefix proofs (`prefix_len > 0`)
/// that failed closed to full shadow diffing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct UploadRejectCounts {
    pub no_shadow_baseline: u64,
    pub stream_or_paint_mismatch: u64,
    pub device_or_buffer_changed: u64,
    pub atlas_epoch_changed: u64,
    pub image_epoch_changed: u64,
    pub surface_or_env_changed: u64,
    pub layer_or_effect_active: u64,
    pub guard_mismatch: u64,
}

impl UploadRejectCounts {
    /// Sum of all eight non-empty prefix rejection categories.
    #[inline]
    pub const fn total(&self) -> u64 {
        self.no_shadow_baseline
            .saturating_add(self.stream_or_paint_mismatch)
            .saturating_add(self.device_or_buffer_changed)
            .saturating_add(self.atlas_epoch_changed)
            .saturating_add(self.image_epoch_changed)
            .saturating_add(self.surface_or_env_changed)
            .saturating_add(self.layer_or_effect_active)
            .saturating_add(self.guard_mismatch)
    }

    /// Returns `true` when every rejection counter is greater than or equal to `prev`.
    #[inline]
    pub const fn is_monotonic_from(&self, prev: &Self) -> bool {
        self.no_shadow_baseline >= prev.no_shadow_baseline
            && self.stream_or_paint_mismatch >= prev.stream_or_paint_mismatch
            && self.device_or_buffer_changed >= prev.device_or_buffer_changed
            && self.atlas_epoch_changed >= prev.atlas_epoch_changed
            && self.image_epoch_changed >= prev.image_epoch_changed
            && self.surface_or_env_changed >= prev.surface_or_env_changed
            && self.layer_or_effect_active >= prev.layer_or_effect_active
            && self.guard_mismatch >= prev.guard_mismatch
    }

    /// Computes `self - baseline` per rejection reason when monotonic.
    #[inline]
    pub const fn checked_delta_since(&self, baseline: &Self) -> Option<Self> {
        if !self.is_monotonic_from(baseline) {
            return None;
        }
        Some(Self {
            no_shadow_baseline: self.no_shadow_baseline - baseline.no_shadow_baseline,
            stream_or_paint_mismatch: self.stream_or_paint_mismatch
                - baseline.stream_or_paint_mismatch,
            device_or_buffer_changed: self.device_or_buffer_changed
                - baseline.device_or_buffer_changed,
            atlas_epoch_changed: self.atlas_epoch_changed - baseline.atlas_epoch_changed,
            image_epoch_changed: self.image_epoch_changed - baseline.image_epoch_changed,
            surface_or_env_changed: self.surface_or_env_changed - baseline.surface_or_env_changed,
            layer_or_effect_active: self.layer_or_effect_active - baseline.layer_or_effect_active,
            guard_mismatch: self.guard_mismatch - baseline.guard_mismatch,
        })
    }
}

/// Cumulative GPU instance-buffer diffing and verified prefix-skip counters for one renderer epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct UploadFastPathSnapshot {
    device_epoch: u64,
    stats_epoch: u64,
    /// Total `Renderer::write_instances` calls observed (distinct from desktop window presents).
    pub write_calls: u64,
    /// Subset of `write_calls` handled via `write_patched_slots` (loop-only patched calls).
    pub patched_calls: u64,
    /// `write_instances` calls where a verified non-empty `[0..prefix_len)` skipped shadow diffing.
    pub prefix_hits: u64,
    /// `write_instances` calls where a candidate `prefix_len > 0` failed closed to full diffing.
    pub prefix_fallbacks: u64,
    pub skipped_prefix_instances: u64,
    pub skipped_prefix_bytes: u64,
    pub scanned_instances: u64,
    pub scanned_bytes: u64,
    pub compared_instances: u64,
    pub proof_compared_instances: u64,
    pub uploaded_spans: u64,
    pub uploaded_instances: u64,
    pub uploaded_bytes: u64,
    /// Rejection reasons for `prefix_fallbacks` (rejected non-empty candidate proofs only).
    pub reject_reasons: UploadRejectCounts,
}

impl UploadFastPathSnapshot {
    /// Creates an empty zero-initialized upload fast-path snapshot.
    #[inline]
    pub const fn new() -> Self {
        Self {
            device_epoch: 0,
            stats_epoch: 0,
            write_calls: 0,
            patched_calls: 0,
            prefix_hits: 0,
            prefix_fallbacks: 0,
            skipped_prefix_instances: 0,
            skipped_prefix_bytes: 0,
            scanned_instances: 0,
            scanned_bytes: 0,
            compared_instances: 0,
            proof_compared_instances: 0,
            uploaded_spans: 0,
            uploaded_instances: 0,
            uploaded_bytes: 0,
            reject_reasons: UploadRejectCounts {
                no_shadow_baseline: 0,
                stream_or_paint_mismatch: 0,
                device_or_buffer_changed: 0,
                atlas_epoch_changed: 0,
                image_epoch_changed: 0,
                surface_or_env_changed: 0,
                layer_or_effect_active: 0,
                guard_mismatch: 0,
            },
        }
    }

    /// Tags this snapshot with the renderer's internal `(device_epoch, stats_epoch)` producer key.
    #[inline]
    pub const fn with_producer(mut self, device_epoch: u64, stats_epoch: u64) -> Self {
        self.device_epoch = device_epoch;
        self.stats_epoch = stats_epoch;
        self
    }

    /// Opaque internal `(device_epoch, stats_epoch)` identity detecting renderer recreation,
    /// device changes, parking resets, or explicit counter resets. Never serialize to JSON or UI.
    #[inline]
    pub const fn producer_key(&self) -> (u64, u64) {
        (self.device_epoch, self.stats_epoch)
    }

    /// Non-patched `write_instances` calls that carried no candidate prefix proof (`None` or
    /// `prefix_len == 0`).
    #[inline]
    pub const fn no_candidate_calls(&self) -> u64 {
        self.write_calls.saturating_sub(
            self.patched_calls
                .saturating_add(self.prefix_hits)
                .saturating_add(self.prefix_fallbacks),
        )
    }

    /// Returns `true` when `self` comes from the same renderer producer epoch as `prev` and every
    /// counter (including derived `no_candidate_calls`) is monotonically non-decreasing.
    #[inline]
    pub const fn is_monotonic_from(&self, prev: &Self) -> bool {
        self.device_epoch == prev.device_epoch
            && self.stats_epoch == prev.stats_epoch
            && self.write_calls >= prev.write_calls
            && self.patched_calls >= prev.patched_calls
            && self.prefix_hits >= prev.prefix_hits
            && self.prefix_fallbacks >= prev.prefix_fallbacks
            && self.no_candidate_calls() >= prev.no_candidate_calls()
            && self.skipped_prefix_instances >= prev.skipped_prefix_instances
            && self.skipped_prefix_bytes >= prev.skipped_prefix_bytes
            && self.scanned_instances >= prev.scanned_instances
            && self.scanned_bytes >= prev.scanned_bytes
            && self.compared_instances >= prev.compared_instances
            && self.proof_compared_instances >= prev.proof_compared_instances
            && self.uploaded_spans >= prev.uploaded_spans
            && self.uploaded_instances >= prev.uploaded_instances
            && self.uploaded_bytes >= prev.uploaded_bytes
            && self.reject_reasons.is_monotonic_from(&prev.reject_reasons)
    }

    /// Computes `self - baseline` across all counters when emitted by the same renderer producer
    /// epoch with monotonic counters.
    #[inline]
    pub const fn checked_delta_since(&self, baseline: &Self) -> Option<Self> {
        if !self.is_monotonic_from(baseline) {
            return None;
        }
        let Some(reject_reasons) = self
            .reject_reasons
            .checked_delta_since(&baseline.reject_reasons)
        else {
            return None;
        };
        Some(Self {
            device_epoch: 0,
            stats_epoch: 0,
            write_calls: self.write_calls - baseline.write_calls,
            patched_calls: self.patched_calls - baseline.patched_calls,
            prefix_hits: self.prefix_hits - baseline.prefix_hits,
            prefix_fallbacks: self.prefix_fallbacks - baseline.prefix_fallbacks,
            skipped_prefix_instances: self.skipped_prefix_instances
                - baseline.skipped_prefix_instances,
            skipped_prefix_bytes: self.skipped_prefix_bytes - baseline.skipped_prefix_bytes,
            scanned_instances: self.scanned_instances - baseline.scanned_instances,
            scanned_bytes: self.scanned_bytes - baseline.scanned_bytes,
            compared_instances: self.compared_instances - baseline.compared_instances,
            proof_compared_instances: self.proof_compared_instances
                - baseline.proof_compared_instances,
            uploaded_spans: self.uploaded_spans - baseline.uploaded_spans,
            uploaded_instances: self.uploaded_instances - baseline.uploaded_instances,
            uploaded_bytes: self.uploaded_bytes - baseline.uploaded_bytes,
            reject_reasons,
        })
    }
}

/// Borrowed per-window cumulative fast-path counter snapshot delivered immediately before the
/// corresponding [`super::stage::FrameObservation::Encoded`] report on enabled attempts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameFastPaths {
    gate_epoch: u64,
    seq: u64,
    remount: RemountFastPathSnapshot,
    upload: Option<UploadFastPathSnapshot>,
    damage: Option<super::gpu::DamageFastPathSnapshot>,
    paint_keep: Option<PaintKeepFastPathSnapshot>,
    pose: Option<PoseFastPathSnapshot>,
    pacing: Option<PacingFastPathSnapshot>,
    spatial: Option<SpatialFastPathSnapshot>,
}

impl FrameFastPaths {
    /// Constructs a per-window fast-path counter snapshot for attempt `seq` under `gate_epoch`.
    #[inline]
    pub const fn new(
        gate_epoch: u64,
        seq: u64,
        remount: RemountFastPathSnapshot,
        upload: Option<UploadFastPathSnapshot>,
    ) -> Self {
        Self {
            gate_epoch,
            seq,
            remount,
            upload,
            damage: None,
            paint_keep: None,
            pose: None,
            pacing: None,
            spatial: None,
        }
    }

    /// Attaches cumulative GPU partial-damage vs whole-frame fallback totals for this window.
    #[inline]
    pub const fn with_damage(mut self, damage: Option<super::gpu::DamageFastPathSnapshot>) -> Self {
        self.damage = damage;
        self
    }

    /// Attaches cumulative paint-keep reuse and miss-reason totals for this window.
    #[inline]
    pub const fn with_paint_keep(mut self, paint_keep: Option<PaintKeepFastPathSnapshot>) -> Self {
        self.paint_keep = paint_keep;
        self
    }

    /// Attaches cumulative GPU pose-only retained scroll totals for this window.
    #[inline]
    pub const fn with_pose(mut self, pose: Option<PoseFastPathSnapshot>) -> Self {
        self.pose = pose;
        self
    }

    /// Attaches cumulative display-link pacing, acquire-miss, and scanout totals for this window.
    #[inline]
    pub const fn with_pacing(mut self, pacing: Option<PacingFastPathSnapshot>) -> Self {
        self.pacing = pacing;
        self
    }

    /// Attaches active spatial-node count and cumulative chunk-arena upload totals for this window.
    #[inline]
    pub const fn with_spatial(mut self, spatial: Option<SpatialFastPathSnapshot>) -> Self {
        self.spatial = spatial;
        self
    }

    /// Monotonic [`super::stage::FrameGate`] toggle epoch latched at redraw entry for this frame.
    #[inline]
    pub const fn gate_epoch(&self) -> u64 {
        self.gate_epoch
    }

    /// Per-window frame sequence number matching the immediately following
    /// [`super::encoded::FrameEncoded::seq`].
    #[inline]
    pub const fn seq(&self) -> u64 {
        self.seq
    }

    /// Cumulative `LayoutBoundary` remount admission and blocker totals for this window's runtime.
    #[inline]
    pub const fn remount(&self) -> &RemountFastPathSnapshot {
        &self.remount
    }

    /// Cumulative GPU upload prefix-skip and diff totals when a live GPU renderer drew this frame;
    /// `None` on CPU-only or unavailable-renderer frames.
    #[inline]
    pub const fn upload(&self) -> Option<&UploadFastPathSnapshot> {
        self.upload.as_ref()
    }

    /// Cumulative GPU partial-damage and whole-frame fallback totals when a live GPU surface drew
    /// this frame; `None` on CPU-only or synthetic frames without damage telemetry.
    #[inline]
    pub const fn damage(&self) -> Option<&super::gpu::DamageFastPathSnapshot> {
        self.damage.as_ref()
    }

    /// Cumulative paint-keep hit/miss and build-path totals when supplied by the host.
    #[inline]
    pub const fn paint_keep(&self) -> Option<&PaintKeepFastPathSnapshot> {
        self.paint_keep.as_ref()
    }

    /// Cumulative GPU pose-only retained scroll totals when supplied by the host.
    #[inline]
    pub const fn pose(&self) -> Option<&PoseFastPathSnapshot> {
        self.pose.as_ref()
    }

    /// Cumulative display-link pacing, acquire-miss, and scanout totals when supplied by the host.
    #[inline]
    pub const fn pacing(&self) -> Option<&PacingFastPathSnapshot> {
        self.pacing.as_ref()
    }

    /// Active spatial-node count and cumulative chunk-arena upload totals when supplied by the host.
    #[inline]
    pub const fn spatial(&self) -> Option<&SpatialFastPathSnapshot> {
        self.spatial.as_ref()
    }
}
#[cfg(test)]
#[path = "fast_paths_tests.rs"]
mod tests;
