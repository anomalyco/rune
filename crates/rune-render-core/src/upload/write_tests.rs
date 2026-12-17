use std::ops::Range;

use bytemuck::Zeroable as _;

use crate::draw::compact_glyph::for_each_repair_range;
use crate::upload::image_fast::{SpanImageScan, is_promotable_unit_image};
use crate::{Instance, KIND_IMAGE, KIND_RECT, NO_CLIP, shader_consts};

use super::flush::{WideWriteStats, flush_wide_with_compact};
use super::spans::{push_dirty_bytes, push_dirty_bytes_with_stride};
use super::super::{
    NATIVE_WIDE_HOLE_COALESCE_MAX, WASM_WIDE_COALESCE_MAX_SKIPPED, WASM_WIDE_HOLE_COALESCE_MAX,
    WIDE_COALESCE_MAX_SKIPPED, WIDE_HOLE_COALESCE_MAX, for_each_excluding_coalesced,
};
use super::{GlobalsWritePlan, plan_globals_write};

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
