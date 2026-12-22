use std::ops::Range;

use bytemuck::Zeroable as _;

use crate::instance::{Instance, KIND_RECT, Kind, LayerSpec, NO_CLIP};
use crate::upload::block_hash::same;
use crate::upload::image_fast::SpanImageScan;
use crate::upload::{DiffOutcome, Uploads};

use super::super::flatten_layers_into;
use super::{
    INLINE_PREV_SCOPES, dirty_spans_have_layer_marker, patched_has_layer_marker,
    resolve_flatten_active, sync_flattened_uploads_incremental,
};

fn rect(x: f32, alpha: f32, clip: [f32; 4]) -> Instance {
    Instance {
        rect: [x, 0.0, 20.0, 20.0],
        fill: [1.0, 0.5, 0.25, alpha],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    }
}

fn layer_with(clip: [f32; 4], alpha: f32) -> Instance {
    let mut inst = Instance::begin_layer([0.0, 0.0, 100.0, 100.0], clip, LayerSpec::default());
    inst.fill[3] = alpha;
    inst
}

fn unchanged_prefix_len(first_changed: Option<usize>, uploaded_any: bool, len: usize) -> usize {
    if !uploaded_any { len } else { first_changed.unwrap_or(0) }
}

fn expected_flat_bytes(uploads: &Uploads) -> usize {
    uploads.flat_layers.capacity() * std::mem::size_of::<Instance>()
        + uploads.flat_layer_scopes.capacity() * std::mem::size_of::<(u32, u32)>()
}

fn run_sync(
    uploads: &mut Uploads,
    instances: &[Instance],
    stops: [f32; 2],
    was_flat: bool,
    flatten_active: bool,
    can_patch_shadow: bool,
    dirty: &mut Vec<(Range<usize>, SpanImageScan)>,
    first_changed: Option<usize>,
) -> (DiffOutcome, Option<usize>, bool, usize) {
    let mut diff = DiffOutcome {
        uploaded_spans: dirty.len() as u64,
        uploaded_instances: dirty.iter().map(|(r, _)| r.len() as u64).sum(),
        first_changed,
        ..DiffOutcome::default()
    };
    let mut prev_len = Some(instances.len());
    let (mut needs_compact, mut first_dirty) = (false, 0usize);
    sync_flattened_uploads_incremental(
        uploads,
        instances,
        stops,
        was_flat,
        flatten_active,
        can_patch_shadow,
        false,
        true,
        dirty,
        &mut needs_compact,
        &mut first_dirty,
        &mut diff,
        &mut prev_len,
    );
    (diff, prev_len, needs_compact, first_dirty)
}

#[test]
fn patched_marker_check_guards_bounds_and_detects_layer_markers() {
    let instances = [
        rect(0.0, 1.0, NO_CLIP),
        layer_with([0.0, 0.0, 10.0, 10.0], 1.0),
        Instance::end_layer(),
    ];
    assert!(!patched_has_layer_marker(&instances, &[]));
    assert!(!patched_has_layer_marker(&instances, &[0, 3, u32::MAX]));
    assert!(patched_has_layer_marker(&instances, &[0, 1]));
    assert!(patched_has_layer_marker(&instances, &[2]));
    assert!(!patched_has_layer_marker(&[], &[0, 1]));
}

#[test]
fn resolve_flatten_active_scans_only_dirty_spans_when_proven_and_fails_closed() {
    let instances = [
        rect(0.0, 1.0, NO_CLIP),
        rect(1.0, 1.0, NO_CLIP),
        layer_with(NO_CLIP, 1.0),
        rect(3.0, 1.0, NO_CLIP),
        Instance::end_layer(),
    ];
    let (rev_s, rev_e) = (4usize, 2usize);
    let clean_dirty = [
        (0..2, SpanImageScan::ProvenNone),
        (rev_s..rev_e, SpanImageScan::Unknown),
        (9..12, SpanImageScan::Unknown),
    ];
    assert!(!dirty_spans_have_layer_marker(&instances, &clean_dirty));
    assert!(dirty_spans_have_layer_marker(&instances, &[(1..3, SpanImageScan::Unknown)]));
    assert!(dirty_spans_have_layer_marker(&instances, &[(4..9, SpanImageScan::Unknown)]));

    // `can_flatten == false` always returns `false`.
    assert!(!resolve_flatten_active(false, false, false, true, &instances, &clean_dirty));
    // Proven marker-free shadow scans only `dirty_spans` (ignores marker outside dirty spans).
    assert!(!resolve_flatten_active(true, false, true, false, &instances, &clean_dirty));
    assert!(resolve_flatten_active(
        true,
        false,
        true,
        false,
        &instances,
        &[(2..3, SpanImageScan::Unknown)],
    ));
    // Fail closed on `was_flat`, unproven shadow, or admitted proof carrying `prefix_has_layers`.
    assert!(resolve_flatten_active(true, true, true, false, &instances, &clean_dirty));
    assert!(resolve_flatten_active(true, false, false, false, &instances, &clean_dirty));
    assert!(resolve_flatten_active(true, false, true, true, &instances, &clean_dirty));
    let plain = [rect(0.0, 1.0, NO_CLIP); 3];
    assert!(!resolve_flatten_active(true, true, false, true, &plain, &[]));
}

#[test]
fn incremental_patch_updates_outside_spans_and_rebuilds_on_scope_or_stop_changes() {
    let stops = [0.25f32, 0.75];
    let clip = [0.0, 0.0, 50.0, 50.0];
    let mut instances = vec![
        rect(0.0, 1.0, NO_CLIP),
        layer_with(clip, 0.5),
        rect(2.0, 1.0, NO_CLIP),
        Instance::end_layer(),
        rect(4.0, 1.0, NO_CLIP),
        Instance::end_layer(),
    ];
    let mut uploads = Uploads::default();
    uploads.srgb = Some((true, true, stops.map(f32::to_bits)));
    let mut dirty = Vec::new();
    let (d1, p1, _, _) = run_sync(&mut uploads, &instances, stops, false, true, false, &mut dirty, None);
    assert_eq!(d1.first_changed, None);
    assert!(p1.is_none());
    assert_eq!(uploads.flat_layer_scopes, vec![(1, 3)]);

    // Patch outside scope `[1..=3]` (and overwrite a stray `LayerEnd` at slot 5):
    // a sentinel planted at `flat_layers[2]` survives, proving no full re-flatten ran.
    let sentinel = rect(999.0, 0.125, NO_CLIP);
    let saved_child = uploads.flat_layers[2];
    uploads.flat_layers[2] = sentinel;
    instances[4] = rect(44.0, 0.75, NO_CLIP);
    instances[5] = rect(55.0, 0.5, NO_CLIP);
    dirty = vec![(4..6, SpanImageScan::ProvenNone)];
    let (d2, p2, nc2, _) =
        run_sync(&mut uploads, &instances, stops, true, true, true, &mut dirty, Some(4));
    assert!(same(&uploads.flat_layers[2..3], &[sentinel]));
    assert!(same(&uploads.flat_layers[4..6], &instances[4..6]));
    assert_eq!(dirty, vec![(4..6, SpanImageScan::ProvenNone)]);
    assert!(!d2.rebatch && !nc2 && p2 == Some(instances.len()));
    assert_eq!(d2.first_changed, Some(4));
    assert_eq!(unchanged_prefix_len(d2.first_changed, true, instances.len()), 4);

    // Header edit expands `[1..=3]` and `unchanged_prefix` clamps to `1`; empty dirty stays `len`.
    assert_eq!(unchanged_prefix_len(None, false, instances.len()), instances.len());
    // Restoring the sentinel yields bit-for-bit parity with a fresh full flatten.
    uploads.flat_layers[2] = saved_child;
    let (mut fresh_out, mut fresh_scopes) = (Vec::new(), Vec::new());
    flatten_layers_into(&instances, stops, &mut fresh_out, &mut fresh_scopes);
    assert!(same(&uploads.flat_layers, &fresh_out));
    assert_eq!(uploads.flat_layer_scopes, fresh_scopes);

    // Touching inclusive scope `end` (`3..4`), header (`1..2`), interior (`2..3`),
    // `can_patch_shadow == false`, missing `flat_layers`, or changed `fade_stops` rebuilds.
    for (label, span, stops_next, clear_srgb, can_patch, clear_flat, expect_fc) in [
        ("end", 3..4, stops, false, true, false, Some(3)),
        ("interior", 2..3, stops, false, true, false, Some(2)),
        ("header", 1..2, stops, false, true, false, Some(1)),
        ("no_shadow", 4..5, stops, false, false, false, Some(4)),
        ("cleared_flat", 4..5, stops, false, true, true, Some(4)),
        ("stops_changed", 4..5, [0.1, 0.9], false, true, false, None),
        ("srgb_none", 4..5, stops, true, true, false, None),
    ] {
        uploads.srgb = if clear_srgb { None } else { Some((true, true, stops.map(f32::to_bits))) };
        uploads.flat_layers[2] = sentinel;
        if clear_flat {
            uploads.flat_layers.clear();
        }
        let mut d = vec![(span.clone(), SpanImageScan::ProvenNone)];
        let (diff, _, _, _) =
            run_sync(&mut uploads, &instances, stops_next, true, true, can_patch, &mut d, Some(span.start));
        assert!(!same(&uploads.flat_layers[2..3], &[sentinel]), "{label} must rebuild");
        assert_eq!(diff.first_changed, expect_fc, "{label} first_changed");
        assert_eq!(
            unchanged_prefix_len(diff.first_changed, true, instances.len()),
            expect_fc.unwrap_or(0),
            "{label} unchanged_prefix",
        );
        if label == "header" {
            assert_eq!(d, vec![(1..4, SpanImageScan::Unknown)]);
        }
    }

    // Introducing a new layer in a dirty span outside existing scopes forces a full rebuild.
    uploads.srgb = Some((true, true, stops.map(f32::to_bits)));
    uploads.flat_layers[2] = sentinel;
    instances[0] = layer_with(NO_CLIP, 1.0);
    let mut d = vec![(0..1, SpanImageScan::Unknown)];
    let (diff, p_len, _, _) =
        run_sync(&mut uploads, &instances, stops, true, true, true, &mut d, Some(0));
    assert!(!same(&uploads.flat_layers[2..3], &[sentinel]));
    assert_eq!(diff.first_changed, None);
    assert!(p_len.is_none());
    assert_eq!(d, vec![(0..instances.len(), SpanImageScan::Unknown)]);
    assert_eq!(uploads.flat_layer_scopes.len(), 2);

    // Turning flattening off clears active vectors and marks full buffer dirty.
    let mut d = Vec::new();
    let (diff, p_len, _, _) =
        run_sync(&mut uploads, &instances, stops, true, false, true, &mut d, None);
    assert!(!uploads.flat_layers_active);
    assert!(uploads.flat_layers.is_empty() && uploads.flat_layer_scopes.is_empty());
    assert_eq!(diff.first_changed, None);
    assert!(p_len.is_none());
    assert_eq!(d, vec![(0..instances.len(), SpanImageScan::Unknown)]);
}

#[test]
fn flat_layer_scopes_retains_capacity_across_frames_and_matches_gauge() {
    let stops = [0.0f32; 2];
    for scope_count in [1usize, INLINE_PREV_SCOPES + 4] {
        let mut instances = Vec::with_capacity(scope_count * 3);
        for i in 0..scope_count {
            instances.push(layer_with(NO_CLIP, 1.0));
            instances.push(rect(i as f32, 1.0, NO_CLIP));
            instances.push(Instance::end_layer());
        }
        let mut uploads = Uploads::default();
        uploads.srgb = Some((true, true, stops.map(f32::to_bits)));
        let mut dirty = Vec::new();
        let (d_init, p_init, _, _) =
            run_sync(&mut uploads, &instances, stops, false, true, false, &mut dirty, None);
        assert!(d_init.rebatch && p_init.is_none());
        let cap = uploads.flat_layer_scopes.capacity();
        let ptr = uploads.flat_layer_scopes.as_ptr();
        assert!(cap >= scope_count);

        // Full rebuild (interior dirty) keeps `flat_layer_scopes` backing allocation intact.
        dirty = vec![(1..2, SpanImageScan::Unknown)];
        let (d_reb, p_reb, _, _) =
            run_sync(&mut uploads, &instances, stops, true, true, true, &mut dirty, Some(1));
        assert!(d_reb.rebatch && p_reb.is_none());
        assert_eq!(uploads.flat_layer_scopes.capacity(), cap);
        assert_eq!(uploads.flat_layer_scopes.as_ptr(), ptr);

        uploads.sync_gauge();
        if procwatch::gauges_enabled() {
            assert_eq!(uploads.gauge.bytes(), expected_flat_bytes(&uploads));
        }
        uploads.forget_instances();
        assert_eq!(uploads.flat_layer_scopes.capacity(), 0);
        if procwatch::gauges_enabled() {
            assert_eq!(uploads.gauge.bytes(), 0);
        }
    }
}

#[test]
fn flatten_bulk_copy_and_deep_nesting_spill_match_expected() {
    let plain = [rect(1.0, 1.0, NO_CLIP), rect(2.0, 0.5, NO_CLIP)];
    let (mut out, mut scopes) = (Vec::new(), Vec::new());
    flatten_layers_into(&plain, [0.0; 2], &mut out, &mut scopes);
    assert!(same(&out, &plain));
    assert!(scopes.is_empty());

    // 10 nested layers exceed inline `SmallVec` depth 8; surround with top-level runs & stray end.
    let depth = 10usize;
    let mut instances = vec![rect(0.0, 1.0, NO_CLIP), rect(1.0, 1.0, NO_CLIP)];
    for _ in 0..depth {
        instances.push(layer_with([0.0, 0.0, 40.0, 40.0], 0.5));
    }
    instances.push(rect(2.0, 1.0, NO_CLIP));
    for _ in 0..depth {
        instances.push(Instance::end_layer());
    }
    instances.push(rect(3.0, 1.0, NO_CLIP));
    instances.push(Instance::end_layer());
    instances.push(rect(4.0, 1.0, NO_CLIP));
    instances.push(layer_with(NO_CLIP, 1.0));
    let tail_rect = rect(5.0, 1.0, NO_CLIP);
    instances.push(tail_rect);

    flatten_layers_into(&instances, [0.0; 2], &mut out, &mut scopes);
    assert_eq!(out.len(), instances.len());
    assert!(same(&out[0..2], &instances[0..2]));
    assert_eq!(out[2 + depth].fill[3], 0.5f32.powi(depth as i32));
    assert_eq!(out[2 + depth].clip, [0.0, 0.0, 40.0, 40.0]);
    let after_nested = 3 + 2 * depth;
    assert!(same(&out[after_nested..=after_nested], &instances[after_nested..=after_nested]));
    assert_eq!(out[after_nested + 1].kind(), Some(Kind::Rect));
    assert_eq!(out[after_nested + 1].clip, [0.0; 4]);
    assert!(same(&out[after_nested + 2..=after_nested + 2], &instances[after_nested + 2..=after_nested + 2]));
    assert!(same(&out[after_nested + 4..=after_nested + 4], &[tail_rect]));
    assert_eq!(scopes.len(), depth + 1);
    assert!(scopes.is_sorted_by_key(|&(b, _)| b));
    assert_eq!(scopes[depth], ((after_nested + 3) as u32, (after_nested + 4) as u32));
}

#[test]
fn multi_span_many_scopes_uses_max_end_path_and_rejects_invalid_span_bounds() {
    let stops = [0.0f32; 2];
    let mut instances = Vec::new();
    for i in 0..10usize {
        instances.push(rect((i * 4) as f32, 1.0, NO_CLIP));
        instances.push(layer_with(NO_CLIP, 1.0));
        instances.push(rect((i * 4 + 2) as f32, 1.0, NO_CLIP));
        instances.push(Instance::end_layer());
    }
    let mut uploads = Uploads::default();
    uploads.srgb = Some((true, true, stops.map(f32::to_bits)));
    let mut dirty = Vec::new();
    let (d0, _, _, _) =
        run_sync(&mut uploads, &instances, stops, false, true, false, &mut dirty, None);
    assert!(d0.rebatch);

    let sentinel = rect(777.0, 0.25, NO_CLIP);
    uploads.flat_layers[2] = sentinel;
    instances[0] = rect(100.0, 0.5, NO_CLIP);
    instances[4] = rect(104.0, 0.5, NO_CLIP);
    dirty = vec![(0..1, SpanImageScan::ProvenNone), (4..5, SpanImageScan::ProvenNone)];
    let (d1, p1, _, _) =
        run_sync(&mut uploads, &instances, stops, true, true, true, &mut dirty, Some(0));
    assert!(same(&uploads.flat_layers[2..3], &[sentinel]));
    assert!(same(&uploads.flat_layers[0..1], &instances[0..1]));
    assert!(same(&uploads.flat_layers[4..5], &instances[4..5]));
    assert!(!d1.rebatch && p1 == Some(instances.len()));

    // Second dirty span overlaps scope 9's inclusive end (`39`), forcing a full rebuild.
    dirty = vec![(0..1, SpanImageScan::ProvenNone), (39..40, SpanImageScan::ProvenNone)];
    let (d2, _, _, _) =
        run_sync(&mut uploads, &instances, stops, true, true, true, &mut dirty, Some(0));
    assert!(!same(&uploads.flat_layers[2..3], &[sentinel]));
    assert!(d2.rebatch);

    // Out-of-bounds dirty span fails closed without panicking.
    uploads.flat_layers[2] = sentinel;
    dirty = vec![(0..instances.len() + 1, SpanImageScan::Unknown)];
    let (d3, _, _, _) =
        run_sync(&mut uploads, &instances, stops, true, true, true, &mut dirty, Some(0));
    assert!(!same(&uploads.flat_layers[2..3], &[sentinel]));
    assert!(d3.rebatch);
}
