//! Pure CPU unit tests for maintaining and incrementally updating `Uploads::run_bounds` under
//! `Baseline::Shadow`, preferring `BoundsSource::RunBounds` when valid, and clearing on
//! invalidation/idle shrink.

#![forbid(unsafe_code)]

use std::mem::size_of;

use bytemuck::Zeroable;

use crate::draw::runs::hoist::{build_run_bounds, build_run_bounds_from};
use crate::draw::runs::{BoundsSource, RunBound};
use crate::draw::{RunKind, select_hoist_bounds};
use crate::{Instance, KIND_GLYPH, KIND_RECT, KIND_SHADOW, NO_CLIP};

use super::block_hash::{Baseline, diff_shadow_with_occ, write_patched_slots_with};
use super::{Uploads, sync_run_bounds};

fn rect_opaque(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.2, 0.4, 0.8, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn rect_rounded(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        radii: [4.0; 4],
        fill: [0.2, 0.4, 0.8, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn rect_empty_clip(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 20.0, 20.0],
        fill: [0.2, 0.4, 0.8, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: [10.0, 10.0, 5.0, 5.0],
        ..Zeroable::zeroed()
    }
}

fn atlas_glyph(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [0.0, 0.0, w, h],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn rotated_glyph(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 12.0, 16.0],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.25, KIND_GLYPH, 0.0, 1.0],
        uv: [0.0, 0.0, 12.0, 16.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn shadow_barrier(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 24.0, 24.0],
        params: [0.0, KIND_SHADOW, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn kinds_of(instances: &[Instance]) -> Vec<RunKind> {
    instances.iter().map(RunKind::of).collect()
}

fn assert_run_bounds_eq(actual: &[RunBound], expected: &[RunBound], ctx: &str) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "{ctx}: run_bounds count mismatch"
    );
    for (idx, (a, e)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(
            (a.start, a.end),
            (e.start, e.end),
            "{ctx}: run {idx} range mismatch"
        );
        if e.bounds[0].is_nan() {
            assert!(
                a.bounds.iter().all(|v| v.is_nan()),
                "{ctx}: run {idx} expected NaN"
            );
        } else {
            assert_eq!(
                a.bounds.map(f32::to_bits),
                e.bounds.map(f32::to_bits),
                "{ctx}: run {idx} bounds mismatch ({:?} vs {:?})",
                a.bounds,
                e.bounds,
            );
        }
    }
}

fn assert_range_bounds_match_instances(rbs: &[RunBound], instances: &[Instance], ctx: &str) {
    let rb_src = BoundsSource::RunBounds(rbs);
    let inst_src = BoundsSource::Instances(instances);
    for rb in rbs {
        let got = rb_src.range_bounds(rb.start..rb.end);
        let want = inst_src.range_bounds(rb.start..rb.end);
        assert_eq!(got, want, "{ctx}: range {}..{} mismatch", rb.start, rb.end);
    }
}

#[test]
fn shadow_run_bounds_stay_valid_across_partial_updates_and_clear_on_invalidation() {
    let mut frame = vec![
        rect_opaque(0.0, 0.0, 20.0, 20.0),
        rect_opaque(24.0, 0.0, 20.0, 20.0),
        atlas_glyph(80.0, 0.0, 12.0, 16.0),
        atlas_glyph(94.0, 0.0, 12.0, 16.0),
        shadow_barrier(140.0, 0.0),
        rect_rounded(200.0, 0.0, 30.0, 20.0),
        rect_rounded(240.0, 0.0, 30.0, 20.0),
    ];
    let mut kinds = kinds_of(&frame);
    let mut uploads = Uploads::default();
    uploads.baseline = Baseline::shadow(frame.clone(), Some(1));

    // Initial build populates `run_bounds` under `Baseline::Shadow` and `select_hoist_bounds`
    // prefers `BoundsSource::RunBounds` over rescanning the shadow slice.
    sync_run_bounds(&mut uploads, &kinds, &frame, false, true, None);
    uploads.sync_gauge();
    assert!(uploads.run_bounds_valid_for(frame.len()));
    assert_eq!(uploads.run_bounds.len(), 3);
    assert!(matches!(
        select_hoist_bounds(&uploads, kinds.len(), uploads.shadow_instances()),
        BoundsSource::RunBounds(_),
    ));
    let mut expected = Vec::new();
    build_run_bounds(&kinds, &frame, &mut expected);
    assert_run_bounds_eq(&uploads.run_bounds, &expected, "initial");
    assert_range_bounds_match_instances(&uploads.run_bounds, &frame, "initial");
    let expected_gauge =
        uploads.baseline.heap_bytes() + uploads.run_bounds.capacity() * size_of::<RunBound>();
    if procwatch::gauges_enabled() {
        assert_eq!(uploads.gauge.bytes(), expected_gauge);
    }

    // Unchanged frame keeps `run_bounds` valid and reuses the exact allocation.
    let cap_before = uploads.run_bounds.capacity();
    let ptr_before = uploads.run_bounds.as_ptr();
    sync_run_bounds(&mut uploads, &kinds, &frame, true, false, None);
    assert!(uploads.run_bounds_valid_for(frame.len()));
    assert_eq!(uploads.run_bounds.capacity(), cap_before);
    assert_eq!(uploads.run_bounds.as_ptr(), ptr_before);

    // Partial diff moving a rounded rect at slot 6 (`first_changed == 6 > 0`) updates the final
    // run box to match full rebuild and `BoundsSource::Instances` while reusing capacity.
    frame[6] = rect_rounded(320.0, 40.0, 50.0, 20.0);
    let diff = match &mut uploads.baseline {
        Baseline::Shadow {
            instances: held, ..
        } => diff_shadow_with_occ(held, &frame, false, false, None, 0).0,
        _ => panic!("expected Baseline::Shadow"),
    };
    assert_eq!(diff.first_changed, Some(6));
    assert!(diff.uploaded_instances > 0);
    assert!(!diff.rebatch);
    sync_run_bounds(&mut uploads, &kinds, &frame, true, true, diff.first_changed);
    build_run_bounds(&kinds, &frame, &mut expected);
    assert!(uploads.run_bounds_valid_for(frame.len()));
    assert_eq!(uploads.run_bounds.as_ptr(), ptr_before);
    assert_run_bounds_eq(&uploads.run_bounds, &expected, "partial shadow diff");
    assert_range_bounds_match_instances(&uploads.run_bounds, &frame, "partial shadow diff");

    // Patched-slot update moving a glyph inside a compact-eligible run at slot 3 also updates
    // `run_bounds` from `first_changed == 3`.
    frame[3] = atlas_glyph(110.0, 4.0, 12.0, 16.0);
    let mut scratch = Vec::new();
    let patched_diff = match &mut uploads.baseline {
        Baseline::Shadow {
            instances: held, ..
        } => write_patched_slots_with(held, &mut scratch, &frame, &[3], false, None, |_, _| {}),
        _ => panic!("expected Baseline::Shadow"),
    };
    assert_eq!(patched_diff.first_changed, Some(3));
    sync_run_bounds(
        &mut uploads,
        &kinds,
        &frame,
        true,
        true,
        patched_diff.first_changed,
    );
    build_run_bounds(&kinds, &frame, &mut expected);
    assert_run_bounds_eq(&uploads.run_bounds, &expected, "patched glyph slot");
    assert_range_bounds_match_instances(&uploads.run_bounds, &frame, "patched glyph slot");

    // Direct invalidation while `Baseline::Shadow` is still live falls back to `Instances`.
    uploads.invalidate_run_bounds();
    assert!(!uploads.run_bounds_valid_for(frame.len()));
    assert!(uploads.run_bounds.is_empty());
    assert!(matches!(
        select_hoist_bounds(&uploads, kinds.len(), uploads.shadow_instances()),
        BoundsSource::Instances(_),
    ));

    // `forget_instances` clears `run_bounds` and drops the shadow; next sync rebuilds cleanly.
    sync_run_bounds(&mut uploads, &kinds, &frame, false, true, None);
    uploads.forget_instances();
    assert!(!uploads.run_bounds_valid_for(frame.len()));
    assert!(uploads.run_bounds.is_empty());
    assert!(matches!(
        select_hoist_bounds(&uploads, kinds.len(), uploads.shadow_instances()),
        BoundsSource::Unavailable,
    ));

    // `invalidate_ui_baseline` demotes to `Hashes` and clears `run_bounds`.
    uploads.baseline = Baseline::shadow(frame.clone(), Some(2));
    sync_run_bounds(&mut uploads, &kinds, &frame, false, true, None);
    uploads.invalidate_ui_baseline();
    assert!(!uploads.run_bounds_valid_for(frame.len()));
    assert!(uploads.run_bounds.is_empty());

    // `shrink_idle` under `Baseline::Shadow` demotes to `Hashes`, clears `run_bounds`, and frees
    // its capacity (syncing the gauge).
    uploads.baseline = Baseline::shadow(frame.clone(), Some(3));
    sync_run_bounds(&mut uploads, &kinds, &frame, false, true, None);
    uploads.shrink_idle();
    assert!(matches!(uploads.baseline, Baseline::Hashes { .. }));
    assert!(!uploads.run_bounds_valid_for(frame.len()));
    assert!(uploads.run_bounds.is_empty());
    assert_eq!(uploads.run_bounds.capacity(), 0);
    assert!(matches!(
        select_hoist_bounds(&uploads, kinds.len(), uploads.shadow_instances()),
        BoundsSource::Unavailable,
    ));
    if procwatch::gauges_enabled() {
        assert_eq!(uploads.gauge.bytes(), uploads.baseline.heap_bytes());
    }

    // Re-syncing after `shrink_idle` on `Baseline::Hashes` restores valid `RunBounds`.
    kinds = kinds_of(&frame);
    sync_run_bounds(&mut uploads, &kinds, &frame, true, false, None);
    assert!(uploads.run_bounds_valid_for(frame.len()));
    assert_run_bounds_eq(&uploads.run_bounds, &expected, "rebuild after shrink_idle");
}

#[test]
fn build_run_bounds_from_matches_full_build_across_boundaries() {
    let base = vec![
        shadow_barrier(0.0, 0.0),
        rect_opaque(10.0, 0.0, 20.0, 10.0),
        rect_opaque(40.0, 0.0, 20.0, 10.0),
        atlas_glyph(80.0, 0.0, 10.0, 12.0),
        atlas_glyph(92.0, 0.0, 10.0, 12.0),
        shadow_barrier(120.0, 0.0),
        shadow_barrier(150.0, 0.0),
        rect_empty_clip(200.0, 0.0),
    ];
    let base_kinds = kinds_of(&base);
    let mut base_rbs = Vec::new();
    build_run_bounds(&base_kinds, &base, &mut base_rbs);

    let check = |name: &str, fc: usize, next: Vec<Instance>| {
        let mut actual = base_rbs.clone();
        let next_kinds = kinds_of(&next);
        build_run_bounds_from(&next_kinds, &next, fc, base.len(), &mut actual);
        let mut expected = Vec::new();
        build_run_bounds(&next_kinds, &next, &mut expected);
        assert_run_bounds_eq(&actual, &expected, name);
        assert_range_bounds_match_instances(&actual, &next, name);
    };

    // 1. Mid-run move and mid-run split into a different hoist group.
    let mut mid_move = base.clone();
    mid_move[2] = rect_opaque(5.0, 5.0, 10.0, 10.0);
    check("mid-run move", 2, mid_move);

    let mut mid_split = base.clone();
    mid_split[2] = rect_rounded(40.0, 0.0, 20.0, 10.0);
    check("mid-run split", 2, mid_split);

    // 2. Exact boundary merge into previous run (valid group 0).
    let mut merge_prev = base.clone();
    merge_prev[3] = rect_opaque(70.0, 0.0, 15.0, 15.0);
    check("merge into previous valid run", 3, merge_prev);

    // 3. Exact boundary change into barrier.
    let mut to_barrier = base.clone();
    to_barrier[3] = shadow_barrier(80.0, 0.0);
    check("boundary to barrier", 3, to_barrier);

    // 4. Inside gap: insert immediately after previous run (merges) vs after a gap slot.
    let mut gap_merge = base.clone();
    gap_merge[5] = atlas_glyph(110.0, 0.0, 10.0, 12.0);
    check("gap start merges into glyph run", 5, gap_merge);

    let mut gap_mid = base.clone();
    gap_mid[6] = atlas_glyph(150.0, 0.0, 10.0, 12.0);
    check("gap middle stays separate", 6, gap_mid);

    // 5. Before first run (`fc == 0`) replaces leading barrier with matching rect.
    let mut lead = base.clone();
    lead[0] = rect_opaque(1.0, 1.0, 5.0, 5.0);
    check("fc=0 leading barrier to rect", 0, lead);

    // 6. Append extending trailing empty-clipped run vs starting a new group.
    let mut append_merge = base.clone();
    append_merge.push(rect_opaque(210.0, 10.0, 15.0, 15.0));
    check("append extends empty-clipped run", base.len(), append_merge);

    let mut append_new = base.clone();
    append_new.push(rect_rounded(250.0, 10.0, 15.0, 15.0));
    check("append starts new group", base.len(), append_new);

    // 7. Pure truncation: mid-run, exact run boundary, inside gap, and to empty.
    check("truncate mid-run", 4, base[..4].to_vec());
    check("truncate exact boundary", 3, base[..3].to_vec());
    check("truncate inside gap", 6, base[..6].to_vec());
    check("truncate to empty", 0, Vec::new());

    // 8. Extending an already-invalid run preserves NaN, and fixing an invalid slot recovers it.
    let mut invalid = vec![
        atlas_glyph(0.0, 0.0, 10.0, 10.0),
        rotated_glyph(20.0, 0.0),
        atlas_glyph(40.0, 0.0, 10.0, 10.0),
    ];
    let mut inv_kinds = kinds_of(&invalid);
    let mut inv_rbs = Vec::new();
    build_run_bounds(&inv_kinds, &invalid, &mut inv_rbs);
    invalid.push(atlas_glyph(60.0, 0.0, 10.0, 10.0));
    inv_kinds = kinds_of(&invalid);
    build_run_bounds_from(&inv_kinds, &invalid, 3, 3, &mut inv_rbs);
    let mut inv_expected = Vec::new();
    build_run_bounds(&inv_kinds, &invalid, &mut inv_expected);
    assert_run_bounds_eq(&inv_rbs, &inv_expected, "extend invalid run keeps NaN");

    invalid[1] = atlas_glyph(20.0, 0.0, 10.0, 10.0);
    inv_kinds = kinds_of(&invalid);
    build_run_bounds_from(&inv_kinds, &invalid, 1, 4, &mut inv_rbs);
    build_run_bounds(&inv_kinds, &invalid, &mut inv_expected);
    assert_run_bounds_eq(&inv_rbs, &inv_expected, "recover fixed invalid run");
    assert_range_bounds_match_instances(&inv_rbs, &invalid, "recover fixed invalid run");
}
