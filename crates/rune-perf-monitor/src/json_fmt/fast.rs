//! Fast-path report JSON serializers (`fastPaths.*`) for `rune.perf.v1`.

use std::io::{self, Write};

use rune_present::{PaintKeepMissReason, PoseDirtySubreason, PoseNoArmedReason, PoseRejectReason};

use super::prim::{ScratchWriter, write_f64, write_json_str, write_u64};
use super::write_opt;
use crate::fast_paths::{
    FastPathsReport, PacingFastPathsReport, PaintKeepFastPathsReport, PoseFastPathsReport,
    SpatialFastPathsReport,
};

fn write_nonzero_kv_u64(
    out: &mut ScratchWriter<'_>,
    entries: impl IntoIterator<Item = (&'static str, u64)>,
) -> io::Result<()> {
    out.write_all(b"{")?;
    let mut first = true;
    for (k, v) in entries {
        if v == 0 {
            continue;
        }
        out.write_all(if first { b" " } else { b", " })?;
        first = false;
        write_json_str(out, k)?;
        out.write_all(b": ")?;
        write_u64(out, v)?;
    }
    out.write_all(if first { b"}" } else { b" }" })
}

pub(super) fn write_fast_paths(
    out: &mut ScratchWriter<'_>,
    fp: &FastPathsReport,
) -> io::Result<()> {
    let r = &fp.remount;
    let b = &r.blockers;
    write!(
        out,
        "{{\n    \"remount\": {{\n      \"observedSamples\": {},\n      \"intervalResets\": {},\n      \"bounded\": {},\n      \"blocked\": {},\n      \"classified\": {},\n      \"boundedRate\": ",
        r.observed_samples,
        r.interval_resets,
        r.bounded,
        r.blocked(),
        r.classified(),
    )?;
    write_opt(out, r.bounded_rate(), write_f64)?;
    write!(
        out,
        ",\n      \"blockers\": {{ \"multiOrItems\": {}, \"sizingOrEpoch\": {}, \"scrollport\": {}, \"boundaryStyle\": {}, \"interiorHazard\": {}, \"crossBoundary\": {}, \"postCheck\": {} }}",
        b.multi_or_items,
        b.sizing_or_epoch,
        b.scrollport,
        b.boundary_style,
        b.interior_hazard,
        b.cross_boundary,
        b.post_check,
    )?;
    let reasons = &b.cross_boundary_reasons;
    write!(
        out,
        ",\n      \"crossBoundaryReasons\": {{ \"layoutRead\": {}, \"scrollportState\": {}, \"exteriorHazard\": {}, \"interiorHazard\": {}, \"ancestorHazard\": {}, \"overlayPortal\": {}, \"shadowCheck\": {} }}\n    }}",
        reasons.layout_read,
        reasons.scrollport_state,
        reasons.exterior_hazard,
        reasons.interior_hazard,
        reasons.ancestor_hazard,
        reasons.overlay_portal,
        reasons.shadow_check,
    )?;
    if let Some(u) = &fp.upload {
        let rr = &u.reject_reasons;
        write!(
            out,
            ",\n    \"upload\": {{\n      \"observedSamples\": {},\n      \"intervalResets\": {},\n      \"writeCalls\": {},\n      \"prefixHits\": {},\n      \"prefixFallbacks\": {},\n      \"candidateCalls\": {},\n      \"noCandidateCalls\": {},\n      \"patchedCalls\": {},\n      \"candidateHitRate\": ",
            u.observed_samples,
            u.interval_resets,
            u.write_calls,
            u.prefix_hits,
            u.prefix_fallbacks,
            u.candidate_calls(),
            u.no_candidate_calls,
            u.patched_calls,
        )?;
        write_opt(out, u.candidate_hit_rate(), write_f64)?;
        out.write_all(b",\n      \"writeCallHitRate\": ")?;
        write_opt(out, u.write_call_hit_rate(), write_f64)?;
        write!(
            out,
            ",\n      \"skippedPrefixInstances\": {},\n      \"skippedPrefixBytes\": {},\n      \"scannedInstances\": {},\n      \"scannedBytes\": {},\n      \"comparedInstances\": {},\n      \"proofComparedInstances\": {},\n      \"uploadedSpans\": {},\n      \"uploadedInstances\": {},\n      \"uploadedBytes\": {},\n      \"rejectReasons\": {{ \"noShadowBaseline\": {}, \"streamOrPaintMismatch\": {}, \"deviceOrBufferChanged\": {}, \"atlasEpochChanged\": {}, \"imageEpochChanged\": {}, \"surfaceOrEnvChanged\": {}, \"layerOrEffectActive\": {}, \"guardMismatch\": {} }}\n    }}",
            u.skipped_prefix_instances,
            u.skipped_prefix_bytes,
            u.scanned_instances,
            u.scanned_bytes,
            u.compared_instances,
            u.proof_compared_instances,
            u.uploaded_spans,
            u.uploaded_instances,
            u.uploaded_bytes,
            rr.no_shadow_baseline,
            rr.stream_or_paint_mismatch,
            rr.device_or_buffer_changed,
            rr.atlas_epoch_changed,
            rr.image_epoch_changed,
            rr.surface_or_env_changed,
            rr.layer_or_effect_active,
            rr.guard_mismatch,
        )?;
    }
    if let Some(d) = &fp.damage {
        let wr = &d.whole_reasons;
        write!(
            out,
            ",\n    \"damage\": {{\n      \"observedSamples\": {},\n      \"intervalResets\": {},\n      \"partialFrames\": {},\n      \"wholeFrames\": {},\n      \"totalFrames\": {},\n      \"partialRate\": ",
            d.observed_samples,
            d.interval_resets,
            d.partial_frames,
            d.whole_frames,
            d.total_frames(),
        )?;
        write_opt(out, d.partial_rate(), write_f64)?;
        out.write_all(b",\n      \"meanDamagePct\": ")?;
        write_opt(out, d.mean_damage_pct(), write_f64)?;
        write!(
            out,
            ",\n      \"wholeReasons\": {{ \"mostChanged\": {}, \"manyChanged\": {}, \"reordered\": {}, \"layerOrEffect\": {}, \"surfaceForcesWhole\": {}, \"keptBehindOrInit\": {}, \"glyphAtlas\": {}, \"image\": {}, \"retainedPose\": {}, \"unfocusedGate\": {}, \"damageGate\": {}, \"tbdrArea\": {}, \"tbdrSize\": {}, \"scrollFallback\": {}, \"dragResize\": {}, \"other\": {} }}\n    }}",
            wr.most_changed,
            wr.many_changed,
            wr.reordered,
            wr.layer_or_effect,
            wr.surface_forces_whole,
            wr.kept_behind_or_init,
            wr.glyph_atlas,
            wr.image,
            wr.retained_pose,
            wr.unfocused_gate,
            wr.damage_gate,
            wr.tbdr_area,
            wr.tbdr_size,
            wr.scroll_fallback,
            wr.drag_resize,
            wr.other,
        )?;
    }
    if let Some(pk) = &fp.paint_keep {
        write_paint_keep(out, pk)?;
    }
    if let Some(ps) = &fp.pose_scroll {
        write_pose_scroll(out, ps)?;
    }
    if let Some(pc) = &fp.pacing {
        write_pacing(out, pc)?;
    }
    if let Some(sp) = &fp.spatial {
        write_spatial(out, sp)?;
    }
    out.write_all(b"\n  }")
}

fn write_paint_keep(out: &mut ScratchWriter<'_>, pk: &PaintKeepFastPathsReport) -> io::Result<()> {
    write!(
        out,
        ",\n    \"paintKeep\": {{\n      \"observedSamples\": {},\n      \"intervalResets\": {},\n      \"framesBuilt\": {},\n      \"doubleBuildFrames\": {},\n      \"retainedRetryFrames\": {},\n      \"idleSkippedFrames\": {},\n      \"shapeSplicedFrames\": {},\n      \"hits\": {},\n      \"unshiftedHits\": {},\n      \"shiftedHits\": {},\n      \"misses\": {},\n      \"hitRate\": ",
        pk.observed_samples,
        pk.interval_resets,
        pk.frames_built,
        pk.double_build_frames,
        pk.retained_retry_frames,
        pk.idle_skipped_frames,
        pk.shape_spliced_frames,
        pk.hits,
        pk.unshifted_hits,
        pk.shifted_hits,
        pk.misses,
    )?;
    write_opt(out, pk.hit_rate(), write_f64)?;
    out.write_all(b",\n      \"missReasons\": ")?;
    write_nonzero_kv_u64(
        out,
        PaintKeepMissReason::ALL
            .iter()
            .map(|r| (r.as_str(), pk.miss_reasons[*r as usize])),
    )?;
    out.write_all(b"\n    }")
}

fn write_pose_scroll(out: &mut ScratchWriter<'_>, ps: &PoseFastPathsReport) -> io::Result<()> {
    let t = &ps.telemetry;
    write!(
        out,
        ",\n    \"poseScroll\": {{\n      \"observedSamples\": {},\n      \"intervalResets\": {},\n      \"wheelFramesTotal\": {},\n      \"poseOnlyFrames\": {},\n      \"poseOnly16bWrites\": {},\n      \"poseOnlyBytesWritten\": {},\n      \"poseChromeFrames\": {},\n      \"poseChromeQuadWrites\": {},\n      \"poseChromeBytesWritten\": {},\n      \"totalPosePayloadBytes\": {},\n      \"rejectedTotal\": {},\n      \"admissionRate\": ",
        ps.observed_samples,
        ps.interval_resets,
        t.wheel_frames_total,
        t.pose_only_frames,
        t.pose_only_16b_writes,
        t.pose_only_bytes_written,
        t.pose_chrome_frames,
        t.pose_chrome_quad_writes,
        t.pose_chrome_bytes_written,
        t.total_pose_payload_bytes(),
        t.rejected_total,
    )?;
    write_opt(out, ps.admission_rate(), write_f64)?;
    write!(
        out,
        ",\n      \"armsCommitted\": {},\n      \"zeroYieldSuppressions\": {},\n      \"blockingAnimSourcesMask\": {},\n      \"rejections\": ",
        t.arms_committed, t.zero_yield_suppressions, t.blocking_anim_sources_mask,
    )?;
    write_nonzero_kv_u64(
        out,
        PoseRejectReason::ALL
            .iter()
            .map(|r| (r.as_str(), t.rejections[*r as usize])),
    )?;
    out.write_all(b",\n      \"noArmedSubreasons\": ")?;
    write_nonzero_kv_u64(
        out,
        PoseNoArmedReason::ALL
            .iter()
            .map(|r| (r.as_str(), t.no_armed_subreasons[*r as usize])),
    )?;
    out.write_all(b",\n      \"dirtySubreasons\": ")?;
    write_nonzero_kv_u64(
        out,
        PoseDirtySubreason::ALL
            .iter()
            .map(|r| (r.as_str(), t.dirty_subreasons[*r as usize])),
    )?;
    out.write_all(b"\n    }")
}

fn write_pacing(out: &mut ScratchWriter<'_>, pc: &PacingFastPathsReport) -> io::Result<()> {
    write!(
        out,
        ",\n    \"pacing\": {{\n      \"observedSamples\": {},\n      \"intervalResets\": {},\n      \"hwPeriodUs\": ",
        pc.observed_samples, pc.interval_resets,
    )?;
    write_opt(
        out,
        (pc.hw_period_us != 0).then_some(u64::from(pc.hw_period_us)),
        write_u64,
    )?;
    out.write_all(b",\n      \"effectivePeriodUs\": ")?;
    write_opt(
        out,
        (pc.effective_period_us != 0).then_some(u64::from(pc.effective_period_us)),
        write_u64,
    )?;
    write!(
        out,
        ",\n      \"admitted\": {{ \"tick\": {}, \"rested\": {}, \"urgent\": {}, \"slotRetry\": {} }},\n      \"quietUnclaimed\": {},\n      \"displayLinkSkips\": ",
        pc.admitted_tick,
        pc.admitted_rested,
        pc.admitted_urgent,
        pc.admitted_slot_retry,
        pc.quiet_unclaimed,
    )?;
    write_nonzero_kv_u64(
        out,
        [
            ("stale", pc.display_link_skips_stale),
            ("submitGap", pc.display_link_skips_submit_gap),
            ("targetGap", pc.display_link_skips_target_gap),
            ("drain", pc.display_link_skips_drain),
        ],
    )?;
    out.write_all(b",\n      \"acquireMisses\": ")?;
    write_nonzero_kv_u64(
        out,
        [
            ("timeout", pc.acquire_misses_timeout),
            ("slotBusy", pc.acquire_misses_slot_busy),
            ("drawableNil", pc.acquire_misses_drawable_nil),
            ("surface", pc.acquire_misses_surface),
        ],
    )?;
    write!(
        out,
        ",\n      \"scanout\": {{ \"onTime\": {}, \"late\": {}, \"dropped\": {} }},\n      \"timerOversleeps\": {{ \"minor\": {}, \"major\": {} }},\n      \"transactionalPresents\": {},\n      \"watchdogRebuilds\": {},\n      \"caTargetPhaseShifts\": {},\n      \"lastTickAgeUs\": {},\n      \"lastRawLeadUs\": {},\n      \"lastTickIntervalUs\": {},\n      \"drain\": {{ \"floorUs\": {}, \"plateauUs\": {}, \"lastPreSkipLagUs\": {}, \"lastPostSkipLagUs\": {}, \"probesImproved\": {}, \"probesUnchanged\": {}, \"probesInconclusive\": {}, \"floorLatches\": {} }}\n    }}",
        pc.scanout_on_time,
        pc.scanout_late,
        pc.scanout_dropped,
        pc.timer_oversleeps_minor,
        pc.timer_oversleeps_major,
        pc.transactional_presents,
        pc.watchdog_rebuilds,
        pc.ca_target_phase_shifts,
        pc.last_tick_age_us,
        pc.last_raw_lead_us,
        pc.last_tick_interval_us,
        pc.drain_floor_us,
        pc.drain_plateau_us,
        pc.drain_last_pre_skip_lag_us,
        pc.drain_last_post_skip_lag_us,
        pc.drain_probes_improved,
        pc.drain_probes_unchanged,
        pc.drain_probes_inconclusive,
        pc.drain_floor_latches,
    )
}

fn write_spatial(out: &mut ScratchWriter<'_>, sp: &SpatialFastPathsReport) -> io::Result<()> {
    write!(
        out,
        ",\n    \"spatial\": {{\n      \"observedSamples\": {},\n      \"intervalResets\": {},\n      \"spatialNodesActive\": {},\n      \"spatialUploadBytes\": {},\n      \"chunkHits\": {},\n      \"chunkMisses\": {}\n    }}",
        sp.observed_samples,
        sp.interval_resets,
        sp.spatial_nodes_active,
        sp.spatial_upload_bytes,
        sp.chunk_hits,
        sp.chunk_misses,
    )
}
