use std::ops::Range;

use bytemuck::Zeroable as _;

use crate::draw::compact_glyph::{for_each_repair_range, span_overlaps_ranges};
use crate::upload::block_hash::{
    BLOCK, ConsumerFirstDirty, MAX_COALESCE_GAP, diff_with_shadow_from_occ_spans, same,
    should_coalesce_shadow_span, write_patched_slots_tracked,
};
use crate::upload::image_fast::{SpanImageScan, is_promotable_unit_image};
use crate::upload::occlude::Occlusion;
use crate::upload::prefix::{UploadCleanSpan, UploadCleanSpans};
use crate::{
    Blend, Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_IMAGE, KIND_RECT, LayerSpec, NO_CLIP,
    shader_consts,
};

use super::flush::{WideWriteStats, flush_wide_with_compact};
use super::spans::{diff_with_shadow_clean_spans, push_dirty_bytes, push_dirty_bytes_with_stride};
use super::super::{
    NATIVE_WIDE_HOLE_COALESCE_MAX, WASM_WIDE_COALESCE_MAX_SKIPPED, WASM_WIDE_HOLE_COALESCE_MAX,
    WIDE_COALESCE_MAX_SKIPPED, WIDE_HOLE_COALESCE_MAX, for_each_excluding_coalesced,
};
use super::{GlobalsWritePlan, patched_preserves_empty_occlusion, plan_globals_write};

fn collect(span: Range<usize>, excluded: &[Range<u32>], max_hole: usize) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    for_each_excluding_coalesced(span, excluded, max_hole, |r| out.push(r));
    out
}

#[test]
fn for_each_excluding_coalesced_bridges_small_holes_and_enforces_waste_budget() {
    // Small interior compact holes within the 25% / 32 KiB budget coalesce into one write.
    // Span len = 400 -> budget = 100; holes = 20 + 40 + 20 = 80 <= 100.
    assert_eq!(
        collect(0..400, &[20..40, 120..160, 260..280], WASM_WIDE_HOLE_COALESCE_MAX),
        vec![0..400],
    );

    // Exact single-hole boundary (span len = 256 -> budget = 64): 64 coalesces, 65 splits.
    assert_eq!(collect(0..256, &[20..84], 64), vec![0..256]);
    assert_eq!(collect(0..400, &[20..85], 64), vec![0..20, 85..400]);

    // Leading and trailing excluded compact runs stay unwritten (only interior holes bridge).
    assert_eq!(
        collect(0..256, &[0..30, 60..80, 226..256], WASM_WIDE_HOLE_COALESCE_MAX),
        vec![30..226],
    );

    // Relative 25% cumulative budget: span len = 200 -> max 50 skipped total.
    // Hole 1 (30) bridges; hole 2 (30 -> 60 > 50) splits cleanly instead of over-writing.
    assert_eq!(
        collect(0..200, &[20..50, 90..120, 150..180], WASM_WIDE_HOLE_COALESCE_MAX),
        vec![0..90, 120..150, 180..200],
    );

    // Absolute 32 KiB (256-instance) cumulative budget prevents 100 small holes from amplifying
    // into 800 KiB of redundant writes.
    let many_holes: Vec<Range<u32>> = (0..100u32)
        .map(|i| {
            let s = 10 + i * 80;
            s..s + 64
        })
        .collect();
    let out = collect(0..9_000, &many_holes, WASM_WIDE_HOLE_COALESCE_MAX);
    let bridged: usize = out
        .iter()
        .map(|r| {
            let mut ex_in_r = 0usize;
            for h in &many_holes {
                let s = (h.start as usize).max(r.start);
                let e = (h.end as usize).min(r.end);
                if e > s {
                    ex_in_r += e - s;
                }
            }
            ex_in_r
        })
        .sum();
    assert!(
        bridged <= WASM_WIDE_COALESCE_MAX_SKIPPED,
        "cumulative bridged slots ({bridged}) exceeded 32 KiB cap ({WASM_WIDE_COALESCE_MAX_SKIPPED})"
    );

    // Fully excluded or empty spans emit nothing.
    assert!(collect(0..100, &[0..100], WASM_WIDE_HOLE_COALESCE_MAX).is_empty());
    assert!(collect(50..50, &[10..20], WASM_WIDE_HOLE_COALESCE_MAX).is_empty());
}

#[test]
fn plan_globals_write_coalesces_combined_update_for_wasm_and_preserves_partial_updates() {
    assert_eq!(plan_globals_write(false, false, true), GlobalsWritePlan::None);
    assert_eq!(plan_globals_write(false, false, false), GlobalsWritePlan::None);
    assert_eq!(plan_globals_write(true, false, true), GlobalsWritePlan::ViewportOnly);
    assert_eq!(plan_globals_write(true, false, false), GlobalsWritePlan::ViewportOnly);
    assert_eq!(plan_globals_write(false, true, true), GlobalsWritePlan::ModeOnly);
    assert_eq!(plan_globals_write(false, true, false), GlobalsWritePlan::ModeOnly);
    assert_eq!(plan_globals_write(true, true, true), GlobalsWritePlan::Combined);
    assert_eq!(plan_globals_write(true, true, false), GlobalsWritePlan::Separate);
}

#[test]
fn native_for_each_excluding_coalesced_bridges_small_holes_and_preserves_repair_parity() {
    assert_eq!(NATIVE_WIDE_HOLE_COALESCE_MAX, 32);
    #[cfg(not(target_arch = "wasm32"))]
    assert_eq!(WIDE_HOLE_COALESCE_MAX, NATIVE_WIDE_HOLE_COALESCE_MAX);
    #[cfg(target_arch = "wasm32")]
    assert_eq!(WIDE_HOLE_COALESCE_MAX, WASM_WIDE_HOLE_COALESCE_MAX);

    // Native threshold = 32 instances (4 KiB): <= 32 bridges, 33 splits cleanly.
    // Span len = 400 -> 25% budget = 100; holes = 16 + 32 + 24 = 72 <= 100 -> 1 write!
    assert_eq!(
        collect(0..400, &[20..36, 100..132, 220..244], NATIVE_WIDE_HOLE_COALESCE_MAX),
        vec![0..400],
    );
    assert_eq!(
        collect(0..400, &[20..53], NATIVE_WIDE_HOLE_COALESCE_MAX),
        vec![0..20, 53..400],
    );

    // Mixed scroll span: several small (8..32) runs + one large (120) compact text run splits
    // around the large run while coalescing the small holes on both sides.
    let excluded = &[10..26u32, 50..74, 120..240, 270..294, 320..340];
    let emitted = collect(0..500, excluded, NATIVE_WIDE_HOLE_COALESCE_MAX);
    assert_eq!(emitted, vec![0..120, 240..500]);

    // Verify `prev_wide_skipped` repair parity across a 2-frame transition:
    // Frame 1 had `prev_skipped` (some bridged by coalescing, some skipped);
    // Frame 2 dirties `dirty_2` with `new_skipped`. Every slot NOT in `new_skipped` must be
    // covered by either Frame 1 wide writes (when unchanged & never skipped), Frame 2 wide
    // writes (`for_each_excluding_coalesced`), or `for_each_repair_range`.
    let total_len = 500usize;
    let prev_skipped: Vec<Range<u32>> = vec![10..26, 50..74, 120..240, 270..294, 320..340];
    let new_skipped: Vec<Range<u32>> = vec![50..74, 150..210, 320..340];
    let dirty_2 = 100..300usize;

    let mut written_or_valid = vec![true; total_len];
    // Mark every `prev_skipped` slot as potentially stale in the wide GPU buffer.
    for r in &prev_skipped {
        for slot in r.start as usize..r.end as usize {
            written_or_valid[slot] = false;
        }
    }
    // Mark every dirty slot in frame 2 as needing fresh wide bytes unless in `new_skipped`.
    for slot in dirty_2.clone() {
        written_or_valid[slot] = false;
    }
    // Frame 2 coalesced wide flush:
    for_each_excluding_coalesced(dirty_2.clone(), &new_skipped, NATIVE_WIDE_HOLE_COALESCE_MAX, |sub| {
        for slot in sub {
            written_or_valid[slot] = true;
        }
    });
    // Frame 2 repair pass (exact same arguments as `sync_compact_and_flush_wide`):
    for_each_repair_range(&prev_skipped, &new_skipped, &[dirty_2], total_len, |repair| {
        for slot in repair {
            written_or_valid[slot] = true;
        }
    });

    for slot in 0..total_len {
        let in_new_compact = new_skipped
            .iter()
            .any(|r| (r.start as usize..r.end as usize).contains(&slot));
        if !in_new_compact {
            assert!(
                written_or_valid[slot],
                "wide slot {slot} left stale after native coalesced flush + repair pass"
            );
        }
    }

    // Cumulative cap still enforces <= WIDE_COALESCE_MAX_SKIPPED (256) on native.
    let many_small: Vec<Range<u32>> = (0..40u32).map(|i| (10 + i * 50)..(10 + i * 50 + 24)).collect();
    let out = collect(0..2_500, &many_small, NATIVE_WIDE_HOLE_COALESCE_MAX);
    let bridged: usize = out
        .iter()
        .map(|r| {
            many_small
                .iter()
                .map(|h| (h.end as usize).min(r.end).saturating_sub((h.start as usize).max(r.start)))
                .sum::<usize>()
        })
        .sum();
    assert!(bridged <= WIDE_COALESCE_MAX_SKIPPED);
}

fn rect_inst(x: f32) -> Instance {
    Instance {
        rect: [x, 0.0, 10.0, 10.0],
        fill: [0.2, 0.4, 0.6, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn promotable_unit_image(x: f32) -> Instance {
    Instance {
        rect: [x, 0.0, 16.0, 16.0],
        fill: [1.0; 4],
        params: [0.0, KIND_IMAGE, 0.0, 1.0],
        uv: [0.0, 0.0, 16.0, 16.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

struct RecordedWide {
    writes: Vec<(u64, Vec<u8>)>,
    stats: WideWriteStats,
}

#[allow(clippy::too_many_arguments)]
fn run_flush(
    instances: &[Instance],
    dirty_spans: &[(Range<usize>, SpanImageScan)],
    prev_skipped: &[Range<u32>],
    new_skipped: &[Range<u32>],
    can_keep_prefix: bool,
    first_dirty: usize,
    max_hole: usize,
    track: bool,
) -> RecordedWide {
    let mut promoted = Vec::new();
    let mut flushed_ranges = Vec::new();
    let mut stats = WideWriteStats::default();
    let mut writes = Vec::new();
    flush_wide_with_compact(
        &mut promoted,
        instances,
        dirty_spans,
        prev_skipped,
        new_skipped,
        &mut flushed_ranges,
        can_keep_prefix,
        first_dirty,
        max_hole,
        track,
        &mut stats,
        |off, bytes| writes.push((off, bytes.to_vec())),
    );
    assert!(flushed_ranges.is_empty());
    RecordedWide { writes, stats }
}

fn assert_recorded_matches_stats(rec: &RecordedWide) {
    let stride = std::mem::size_of::<Instance>() as u64;
    let total_bytes: u64 = rec.writes.iter().map(|(_, b)| b.len() as u64).sum();
    assert_eq!(rec.stats.spans, rec.writes.len() as u64);
    assert_eq!(rec.stats.bytes, total_bytes);
    assert_eq!(rec.stats.instances(), total_bytes / stride);
}

#[test]
fn flush_wide_with_compact_tracks_actual_writes_across_skip_coalesce_repair_image_promote_and_untracked() {
    let stride = std::mem::size_of::<Instance>() as u64;
    let rects: Vec<Instance> = (0..200).map(|i| rect_inst(i as f32 * 4.0)).collect();

    // 1. Unchanged frame (no dirty spans, identical compact skipped ranges): 0 writes.
    let rec = run_flush(&rects, &[], &[10..30], &[10..30], true, 200, NATIVE_WIDE_HOLE_COALESCE_MAX, true);
    assert!(rec.writes.is_empty());
    assert_eq!(rec.stats, WideWriteStats::default());
    assert_eq!(rec.stats.instances(), 0);

    // 2. Fully skipped compact dirty range: 0 wide writes.
    let rec = run_flush(
        &rects,
        &[(0..100, SpanImageScan::ProvenNone)],
        &[],
        &[0..100],
        true,
        0,
        NATIVE_WIDE_HOLE_COALESCE_MAX,
        true,
    );
    assert!(rec.writes.is_empty());
    assert_eq!(rec.stats, WideWriteStats::default());

    // 3. Partially skipped dirty span with compact hole > max_hole (80 > 32): splits into 2 writes.
    let rec = run_flush(
        &rects,
        &[(0..200, SpanImageScan::ProvenNone)],
        &[],
        &[20..100],
        true,
        0,
        NATIVE_WIDE_HOLE_COALESCE_MAX,
        true,
    );
    assert_recorded_matches_stats(&rec);
    assert_eq!(
        rec.writes.iter().map(|(o, b)| (*o, b.len() as u64)).collect::<Vec<_>>(),
        vec![(0, 20 * stride), (100 * stride, 100 * stride)],
    );
    assert_eq!(rec.stats.spans, 2);
    assert_eq!(rec.stats.instances(), 120);

    // 4. Coalesced interior hole <= max_hole (24 <= 32, <= 25% of 200): bridges into 1 wide write.
    let rec = run_flush(
        &rects,
        &[(0..200, SpanImageScan::ProvenNone)],
        &[],
        &[40..64],
        true,
        0,
        NATIVE_WIDE_HOLE_COALESCE_MAX,
        true,
    );
    assert_recorded_matches_stats(&rec);
    assert_eq!(
        rec.writes.iter().map(|(o, b)| (*o, b.len() as u64)).collect::<Vec<_>>(),
        vec![(0, 200 * stride)],
    );
    assert_eq!(rec.stats.spans, 1);
    assert_eq!(rec.stats.instances(), 200);

    // 5a. Compact-exit full repair (empty dirty spans, all previously skipped runs leave compact).
    let rec = run_flush(
        &rects,
        &[],
        &[10..40, 80..110],
        &[],
        true,
        0,
        NATIVE_WIDE_HOLE_COALESCE_MAX,
        true,
    );
    assert_recorded_matches_stats(&rec);
    assert_eq!(
        rec.writes.iter().map(|(o, b)| (*o, b.len() as u64)).collect::<Vec<_>>(),
        vec![(10 * stride, 30 * stride), (80 * stride, 30 * stride)],
    );
    assert_eq!(rec.stats.spans, 2);
    assert_eq!(rec.stats.instances(), 60);

    // 5b. Compact-exit partial repair (dirty span covers 20..30, new_skipped keeps 40..55).
    let rec = run_flush(
        &rects,
        &[(20..30, SpanImageScan::ProvenNone)],
        &[10..60],
        &[40..55],
        true,
        20,
        NATIVE_WIDE_HOLE_COALESCE_MAX,
        true,
    );
    assert_recorded_matches_stats(&rec);
    assert_eq!(
        rec.writes.iter().map(|(o, b)| (*o, b.len() as u64)).collect::<Vec<_>>(),
        vec![
            (20 * stride, 10 * stride),
            (10 * stride, 10 * stride),
            (30 * stride, 10 * stride),
            (55 * stride, 5 * stride),
        ],
    );
    assert_eq!(rec.stats.spans, 4);
    assert_eq!(rec.stats.instances(), 35);

    // 5c. Compact-exit prefix-kept repair vs deferred-event full repair (`can_keep_prefix`).
    let rec = run_flush(
        &rects,
        &[],
        &[10..30, 100..150],
        &[10..30, 100..120],
        true,
        100,
        NATIVE_WIDE_HOLE_COALESCE_MAX,
        true,
    );
    assert_recorded_matches_stats(&rec);
    assert_eq!(
        rec.writes.iter().map(|(o, b)| (*o, b.len() as u64)).collect::<Vec<_>>(),
        vec![(120 * stride, 30 * stride)],
    );
    let rec_deferred = run_flush(
        &rects,
        &[],
        &[10..30, 100..150],
        &[],
        false,
        100,
        NATIVE_WIDE_HOLE_COALESCE_MAX,
        true,
    );
    assert_recorded_matches_stats(&rec_deferred);
    assert_eq!(
        rec_deferred.writes.iter().map(|(o, b)| (*o, b.len() as u64)).collect::<Vec<_>>(),
        vec![(10 * stride, 20 * stride), (100 * stride, 50 * stride)],
    );
    assert_eq!(rec_deferred.stats.spans, 2);
    assert_eq!(rec_deferred.stats.instances(), 70);

    // 6. 1:1 Kind::Image nearest-promotion splits a single dirty span into 3 wide writes.
    let img_span = [
        rect_inst(0.0),
        rect_inst(10.0),
        promotable_unit_image(20.0),
        rect_inst(40.0),
        rect_inst(50.0),
    ];
    assert!(is_promotable_unit_image(&img_span[2]));
    let rec = run_flush(
        &img_span,
        &[(0..5, SpanImageScan::Unknown)],
        &[],
        &[],
        true,
        0,
        NATIVE_WIDE_HOLE_COALESCE_MAX,
        true,
    );
    assert_recorded_matches_stats(&rec);
    assert_eq!(
        rec.writes.iter().map(|(o, b)| (*o, b.len() as u64)).collect::<Vec<_>>(),
        vec![(0, 2 * stride), (2 * stride, stride), (3 * stride, 2 * stride)],
    );
    let promoted_inst: Instance = bytemuck::pod_read_unaligned(&rec.writes[1].1);
    assert_ne!(
        ((promoted_inst.params[2] + 0.5) as u32) & shader_consts::IMAGE_FLAG_NEAREST,
        0,
    );
    assert_eq!(rec.stats.spans, 3);
    assert_eq!(rec.stats.instances(), 5);

    // 7. `track = false` emits identical wide writes while leaving WideWriteStats untouched.
    let rec = run_flush(
        &rects,
        &[(20..30, SpanImageScan::ProvenNone)],
        &[10..60],
        &[40..55],
        true,
        20,
        NATIVE_WIDE_HOLE_COALESCE_MAX,
        false,
    );
    assert_eq!(rec.writes.len(), 4);
    assert_eq!(rec.writes.iter().map(|(_, b)| b.len() as u64).sum::<u64>(), 35 * stride);
    assert_eq!(rec.stats, WideWriteStats::default());
}

#[test]
fn push_dirty_bytes_guards_zero_stride_truncation_and_overflow() {
    let stride = std::mem::size_of::<Instance>();
    let mut dirty = vec![(0..1, SpanImageScan::ProvenNone)];

    // Adjacent write coalesces and resets scan state to Unknown; sub-stride writes are ignored.
    push_dirty_bytes(&mut dirty, stride as u64, 2 * stride);
    push_dirty_bytes(&mut dirty, 3 * stride as u64, stride - 1);
    assert_eq!(dirty, vec![(0..3, SpanImageScan::Unknown)]);

    // Disjoint write appends a new span.
    push_dirty_bytes(&mut dirty, 10 * stride as u64, stride);
    assert_eq!(dirty, vec![(0..3, SpanImageScan::Unknown), (10..11, SpanImageScan::Unknown)]);
    let snapshot = dirty.clone();

    // Zero stride and overflowing start + count must return without panicking or mutating `dirty`.
    push_dirty_bytes_with_stride(&mut dirty, 0, 128, 0);
    push_dirty_bytes_with_stride(&mut dirty, u64::MAX, 1, 1);
    push_dirty_bytes_with_stride(&mut dirty, u64::MAX - 1, 2, 1);
    assert_eq!(dirty, snapshot);

    #[cfg(target_pointer_width = "32")]
    {
        // Offsets whose instance index exceeds `u32::MAX` must not truncate back to slot 0.
        push_dirty_bytes(&mut dirty, (u64::from(u32::MAX) + 1) * (stride as u64), stride);
        push_dirty_bytes(&mut dirty, u64::from(u32::MAX) * (stride as u64), stride);
        assert_eq!(dirty, snapshot);
    }

    #[cfg(target_pointer_width = "64")]
    {
        push_dirty_bytes_with_stride(&mut dirty, u64::MAX - 1, 1, 1);
        assert_eq!(dirty.last(), Some(&((usize::MAX - 1)..usize::MAX, SpanImageScan::Unknown)));
    }
}

fn patched_rect(x: f32, y: f32, w: f32, h: f32, alpha: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.2, 0.4, 0.6, alpha],
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn apply_patched_frame(
    occ: &mut Occlusion,
    held: &mut [Instance],
    instances: &[Instance],
    patched: &[u32],
) {
    let occ_valid = occ.is_valid();
    let prev_len = held.len();
    let keep_empty = patched_preserves_empty_occlusion(occ, held, instances, patched);
    let mut scratch = Vec::new();
    let mut tracked = ConsumerFirstDirty::new(occ_valid, prev_len, instances.len());
    let diff = write_patched_slots_tracked(
        held,
        &mut scratch,
        instances,
        patched,
        occ_valid,
        None,
        &mut tracked,
        |_, _| {},
    );
    if diff.invalidate_occlusion && !keep_empty {
        if occ_valid {
            match tracked.first_occ_changed {
                Some(0) => {
                    let after = tracked
                        .first_occ_changed_after_zero
                        .unwrap_or(instances.len())
                        .min(prev_len);
                    occ.invalidate_slot0_and_from(after);
                }
                Some(fc) => occ.invalidate_from(fc),
                None => occ.invalidate(),
            }
        } else {
            occ.invalidate();
        }
    }
    occ.ensure_for_test(instances);
}

#[test]
fn patched_preserves_empty_occlusion_skips_rebuilds_only_when_sound() {
    // 1. Moving small/translucent slots (including slot 0) keeps empty occlusion with 0 rebuilds.
    let mut held: Vec<Instance> = (0..64)
        .map(|i| patched_rect(400.0 + (i as f32) * 16.0, 400.0, 3.0, 3.0, 1.0))
        .collect();
    held[0] = patched_rect(20.0, 20.0, 10.0, 10.0, 1.0);
    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&held, &[]);
    assert!(occ.is_valid_empty_for(held.len()));
    let rebuilds = occ.rebuilds;

    let mut next = held.clone();
    next[0].rect[0] += 4.0;
    next[32] = patched_rect(100.0, 100.0, 200.0, 200.0, 0.5);
    next[62].rect[1] += 2.0;
    apply_patched_frame(&mut occ, &mut held, &next, &[0, 32, 62]);
    assert_eq!(occ.rebuilds, rebuilds, "unoccluded non-occluder patch must skip rebuild");
    assert!(occ.is_valid_empty_for(next.len()));

    // Out-of-bounds patch slots and mismatched slice lengths fail closed.
    assert!(!patched_preserves_empty_occlusion(&occ, &held, &next, &[next.len() as u32]));
    assert!(!patched_preserves_empty_occlusion(&occ, &held, &next, &[u32::MAX]));
    assert!(!patched_preserves_empty_occlusion(&occ, &held, &next[..next.len() - 1], &[]));

    // 2. Resizing an opaque root rect at slot 0 keeps empty occlusion without rebuilding.
    let mut root_held = vec![
        patched_rect(0.0, 0.0, 1280.0, 800.0, 1.0),
        patched_rect(20.0, 20.0, 10.0, 10.0, 0.5),
    ];
    let mut root_occ = Occlusion::default();
    root_occ.rebuild_with_fences(&root_held, &[]);
    let root_rebuilds = root_occ.rebuilds;
    let mut root_next = root_held.clone();
    root_next[0] = patched_rect(0.0, 0.0, 1440.0, 900.0, 1.0);
    root_next[1].rect[0] += 5.0;
    apply_patched_frame(&mut root_occ, &mut root_held, &root_next, &[0, 1]);
    assert_eq!(root_occ.rebuilds, root_rebuilds);

    // 3. Turning a patched slot `i > 0` into an opaque box invalidates and culls covered slots.
    next[10] = patched_rect(0.0, 0.0, 200.0, 200.0, 1.0);
    apply_patched_frame(&mut occ, &mut held, &next, &[10]);
    assert_eq!(occ.rebuilds, rebuilds + 1);
    assert_eq!(occ.culled_count(), 1);
    assert_eq!(occ.occluded_by(0), Some(10));

    // 4. Transitioning a patched slot to or from Layer/LayerEnd/Effect/BackdropBlur rebuilds.
    let disable_layer = Instance::begin_layer(
        [0.0, 0.0, 300.0, 300.0],
        NO_CLIP,
        LayerSpec { blend: Blend::PlusLighter, ..LayerSpec::default() },
    );
    let effect = Instance {
        rect: [0.0, 0.0, 80.0, 80.0],
        params: [1.0, KIND_EFFECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let blur = Instance {
        rect: [0.0, 0.0, 80.0, 80.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    for barrier in [disable_layer, Instance::end_layer(), effect, blur] {
        let mut b_held = vec![
            patched_rect(0.0, 0.0, 10.0, 10.0, 1.0),
            patched_rect(20.0, 0.0, 10.0, 10.0, 1.0),
            patched_rect(40.0, 0.0, 10.0, 10.0, 1.0),
        ];
        let mut b_occ = Occlusion::default();
        b_occ.rebuild_with_fences(&b_held, &[]);
        let r0 = b_occ.rebuilds;

        let mut to_barrier = b_held.clone();
        to_barrier[1] = barrier;
        apply_patched_frame(&mut b_occ, &mut b_held, &to_barrier, &[1]);
        assert_eq!(b_occ.rebuilds, r0 + 1, "transition to barrier must rebuild");

        let mut from_barrier = b_held.clone();
        from_barrier[1] = patched_rect(60.0, 0.0, 10.0, 10.0, 1.0);
        assert!(!patched_preserves_empty_occlusion(&b_occ, &b_held, &from_barrier, &[1]));
        apply_patched_frame(&mut b_occ, &mut b_held, &from_barrier, &[1]);
        assert_eq!(b_occ.rebuilds, r0 + 2, "transition from barrier must rebuild");
    }

    // 5. Stationary opaque occluder at `i > 0` (`any_occluder == true`, `culled_count == 0`):
    //    moving a small rect underneath it must invalidate and cull it.
    let mut occ_held: Vec<Instance> = (0..64)
        .map(|i| patched_rect(400.0 + (i as f32) * 16.0, 400.0, 10.0, 10.0, 1.0))
        .collect();
    occ_held[50] = patched_rect(0.0, 0.0, 300.0, 300.0, 1.0);
    let mut s_occ = Occlusion::default();
    s_occ.rebuild_with_fences(&occ_held, &[]);
    assert!(s_occ.is_valid_empty_for(occ_held.len()));
    let r_occ = s_occ.rebuilds;
    let mut occ_next = occ_held.clone();
    occ_next[5] = patched_rect(40.0, 40.0, 10.0, 10.0, 1.0);
    apply_patched_frame(&mut s_occ, &mut occ_held, &occ_next, &[5]);
    assert_eq!(s_occ.rebuilds, r_occ + 1);
    assert_eq!(s_occ.culled_count(), 1);
    assert_eq!(s_occ.occluded_by(5), Some(50));

    // 6. Disabling layer present (`any_disable_layer == true`): moving a slot must rebuild.
    let mut d_held = vec![
        disable_layer,
        patched_rect(10.0, 10.0, 8.0, 8.0, 1.0),
        patched_rect(30.0, 10.0, 8.0, 8.0, 1.0),
        Instance::end_layer(),
    ];
    let mut d_occ = Occlusion::default();
    d_occ.rebuild_with_fences(&d_held, &[]);
    assert!(d_occ.is_valid_empty_for(d_held.len()));
    let r_dis = d_occ.rebuilds;
    let mut d_next = d_held.clone();
    d_next[2].rect[0] += 10.0;
    apply_patched_frame(&mut d_occ, &mut d_held, &d_next, &[2]);
    assert_eq!(d_occ.rebuilds, r_dis + 1);
    assert_eq!(d_occ.culled_count(), 0);
}

fn diff_shadow_both_paths(
    base: &[Instance],
    next: &[Instance],
    clean_spans: UploadCleanSpans,
    wide_skipped: &[Range<u32>],
) -> Vec<Range<usize>> {
    let mut held_plain = base.to_vec();
    let mut tracked_plain = ConsumerFirstDirty::new(true, base.len(), next.len());
    let mut spans_plain = Vec::new();
    let (out_plain, _) = diff_with_shadow_from_occ_spans(
        &mut held_plain,
        next,
        true,
        false,
        Some(&[]),
        0,
        0,
        wide_skipped,
        &mut tracked_plain,
        |span, _| spans_plain.push(span),
    );
    assert!(same(&held_plain, next));
    assert_eq!(out_plain.uploaded_spans, spans_plain.len() as u64);
    assert_eq!(
        out_plain.uploaded_instances,
        spans_plain.iter().map(|r| r.len() as u64).sum::<u64>(),
    );

    let mut held_clean = base.to_vec();
    let mut tracked_clean = ConsumerFirstDirty::new(true, base.len(), next.len());
    let mut spans_clean = Vec::new();
    let (out_clean, _) = diff_with_shadow_clean_spans(
        &mut held_clean,
        next,
        true,
        false,
        Some(&[]),
        clean_spans,
        wide_skipped,
        &mut tracked_clean,
        |span, _| spans_clean.push(span),
    );
    assert!(same(&held_clean, next));
    assert_eq!(out_clean, out_plain);
    assert_eq!(spans_clean, spans_plain);
    spans_plain
}

#[test]
fn shadow_span_coalescing_respects_max_gap_and_wide_skipped() {
    assert_eq!(MAX_COALESCE_GAP, 8);
    let base: Vec<Instance> = (0..3 * BLOCK)
        .map(|i| patched_rect((i % 32) as f32 * 8.0, (i / 32) as f32 * 8.0, 6.0, 6.0, 1.0))
        .collect();
    let clean_prefix = UploadCleanSpans::from_edges_and_spans(48, &[], 0, base.len(), true);
    let left = BLOCK - 1;

    // 1. Gaps `<= MAX_COALESCE_GAP` (8) with empty `wide_skipped` coalesce into 1 span.
    for gap in 0..=(MAX_COALESCE_GAP as usize) {
        let right = BLOCK + gap;
        let mut next = base.clone();
        next[left].fill[0] = 0.25;
        next[right].fill[0] = 0.75;
        let spans = diff_shadow_both_paths(&base, &next, clean_prefix, &[]);
        assert_eq!(spans, vec![left..right + 1], "gap={gap} should coalesce");
    }

    // 2. Gaps `9..=64` (including the old `BLOCK = 64` threshold) stay 2 separate spans.
    for gap in [MAX_COALESCE_GAP as usize + 1, 16, 32, BLOCK - 1, BLOCK] {
        let right = BLOCK + gap;
        let mut next = base.clone();
        next[left].fill[0] = 0.25;
        next[right].fill[0] = 0.75;
        let spans = diff_shadow_both_paths(&base, &next, clean_prefix, &[]);
        assert_eq!(
            spans,
            vec![left..left + 1, right..right + 1],
            "gap={gap} must stay split",
        );
    }

    // 3. A 2-instance gap overlapping `wide_skipped` stays 2 spans so
    //    `span_overlaps_ranges(wide_skipped, r)` stays `false` (no spurious `needs_compact_sync`).
    let right_2 = BLOCK + 2;
    let mut next_2 = base.clone();
    next_2[left].fill[0] = 0.25;
    next_2[right_2].fill[0] = 0.75;
    let gap_start = BLOCK as u32;
    let gap_end = right_2 as u32;
    for wide_skipped in [
        &[gap_start..gap_end][..],
        &[gap_start..gap_start + 1][..],
        &[gap_start + 1..gap_end][..],
    ] {
        let spans = diff_shadow_both_paths(&base, &next_2, clean_prefix, wide_skipped);
        assert_eq!(spans, vec![left..left + 1, right_2..right_2 + 1]);
        assert!(!spans.iter().any(|r| span_overlaps_ranges(wide_skipped, r)));
    }
    // Non-overlapping `wide_skipped` runs outside the 2-instance gap still coalesce cleanly.
    let disjoint_ws = [10..left as u32, (right_2 + 1) as u32..(right_2 + 12) as u32];
    assert_eq!(
        diff_shadow_both_paths(&base, &next_2, clean_prefix, &disjoint_ws),
        vec![left..right_2 + 1],
    );

    // 4. Adjacent (`o.end == span.start`) and overlapping spans still coalesce when `wide_skipped`
    //    is non-empty because there is no clean gap between them.
    let mut next_adj = base.clone();
    next_adj[left].fill[0] = 0.25;
    next_adj[BLOCK].fill[0] = 0.75;
    assert_eq!(
        diff_shadow_both_paths(&base, &next_adj, clean_prefix, &[(left as u32 - 2)..(BLOCK as u32 + 4)]),
        vec![left..BLOCK + 1],
    );
    assert!(should_coalesce_shadow_span(&(10..20), &(20..25), &[10..30]));
    assert!(should_coalesce_shadow_span(&(10..20), &(15..25), &[12..18]));
    assert!(should_coalesce_shadow_span(&(10..20), &(12..15), &[10..20]));

    // 5. Interior `UploadCleanSpan` splitting inside `diff_with_shadow_clean_spans` honors the
    //    same gap and `wide_skipped` checks.
    let mut held_split = base.clone();
    let mut tracked_split = ConsumerFirstDirty::new(true, base.len(), next_2.len());
    let mut spans_split = Vec::new();
    let clean_interior = UploadCleanSpans::from_edges_and_spans(
        48,
        &[UploadCleanSpan::new(gap_start, gap_end)],
        0,
        base.len(),
        true,
    );
    let _ = diff_with_shadow_clean_spans(
        &mut held_split,
        &next_2,
        true,
        false,
        Some(&[]),
        clean_interior,
        &[gap_start..gap_end],
        &mut tracked_split,
        |span, _| spans_split.push(span),
    );
    assert!(same(&held_split, &next_2));
    assert_eq!(spans_split, vec![left..left + 1, right_2..right_2 + 1]);
}

#[test]
fn write_patched_slots_skips_out_of_bounds_and_overflow_slots() {
    use crate::upload::block_hash::write_patched_slots_with;

    let a = patched_rect(0.0, 0.0, 20.0, 20.0, 1.0);
    let b = patched_rect(30.0, 0.0, 20.0, 20.0, 1.0);
    let mut scratch = Vec::new();
    let mut writes = 0usize;

    // `held` empty while `instances` is non-empty: must skip instead of panicking on `&held[0..1]`.
    let diff = write_patched_slots_with(&mut [], &mut scratch, &[a], &[0], true, Some(&[]), |_, _| {
        writes += 1;
    });
    assert_eq!(writes, 0);
    assert_eq!(diff.uploaded_spans, 0);
    assert_eq!(diff.uploaded_instances, 0);
    assert_eq!(diff.first_changed, None);

    // `held` shorter than `instances` for both single and coalesced spans, plus `u32::MAX` slots.
    let mut short_held = vec![a];
    let diff = write_patched_slots_with(
        &mut short_held,
        &mut scratch,
        &[a, b],
        &[1, u32::MAX - 1, u32::MAX],
        true,
        Some(&[]),
        |_, _| writes += 1,
    );
    assert_eq!(writes, 0);
    assert_eq!(diff.uploaded_spans, 0);
    assert_eq!(diff.first_changed, None);

    let diff = write_patched_slots_with(
        &mut short_held,
        &mut scratch,
        &[a, b],
        &[0, 1],
        true,
        Some(&[]),
        |_, _| writes += 1,
    );
    assert_eq!(writes, 0);
    assert_eq!(diff.uploaded_spans, 0);

    // Valid in-bounds patched slot still uploads and updates `held`.
    let diff = write_patched_slots_with(
        &mut short_held,
        &mut scratch,
        &[b, a],
        &[0],
        true,
        Some(&[]),
        |_, _| writes += 1,
    );
    assert_eq!(writes, 1);
    assert_eq!(diff.uploaded_spans, 1);
    assert_eq!(diff.uploaded_instances, 1);
    assert_eq!(diff.first_changed, Some(0));
    assert!(same(&short_held, &[b]));
}
