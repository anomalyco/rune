//! Unit tests for in-place `loop_units` patching (`patch_loop_units`, `LoopUnitsState`,
//! `loop_instance_geom_changed`) and non-layer primitive patching inside `has_layer` blocks
//! (`CullScratch::patch_cached_units`).

#![forbid(unsafe_code)]

use std::sync::Arc;

use bytemuck::Zeroable;

use super::*;
use crate::{KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_RECT, LayerSpec, NO_CLIP};

fn rect_inst(rect: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill: [0.3, 0.5, 0.7, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn glyph_inst(rect: [f32; 4], clip: [f32; 4], angle: f32) -> Instance {
    Instance {
        rect,
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [angle, KIND_GLYPH, 0.0, 1.0],
        uv: [0.0, 0.0, 16.0, 16.0],
        clip,
        ..Zeroable::zeroed()
    }
}

fn effect_inst(rect: [f32; 4], clip: [f32; 4], bleed: f32) -> Instance {
    Instance {
        rect,
        params: [0.0, KIND_EFFECT, bleed, 0.0],
        clip,
        ..Zeroable::zeroed()
    }
}

fn blur_inst(rect: [f32; 4], clip: [f32; 4], sigma: f32) -> Instance {
    Instance {
        rect,
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 0.0],
        clip,
        ..Zeroable::zeroed()
    }
}

fn opacity_layer(rect: [f32; 4]) -> Instance {
    Instance::begin_layer(
        rect,
        NO_CLIP,
        LayerSpec {
            opacity: 0.65,
            ..Default::default()
        },
    )
}

#[test]
fn patch_loop_units_matches_fresh_units_for_shimmer_clip_marquee_and_viewport_edges() {
    let size = (1280u32, 720u32);
    let mut insts: Vec<Instance> = (0..320usize)
        .map(|i| {
            let x = (i % 32) as f32 * 36.0;
            let y = (i / 32) as f32 * 40.0;
            if i % 5 == 0 {
                glyph_inst([x, y, 16.0, 18.0], [x, y, x + 16.0, y + 18.0], 0.0)
            } else {
                rect_inst([x, y, 24.0, 16.0])
            }
        })
        .collect();
    insts[180] = effect_inst([100.0, 100.0, 40.0, 30.0], NO_CLIP, 4.0);
    insts[210] = blur_inst([300.0, 200.0, 80.0, 60.0], NO_CLIP, 8.0);

    let mut cached = units(&insts, size).expect("initial units");
    let orig_ptr = cached.as_ptr();
    let orig_cap = cached.capacity();

    // Sweep shimmer clips, shift marquee rect (including viewport exit/re-entry), rotate glyph.
    let marquee_xs = [-60.0f32, -10.0, 50.0, 1270.0, 1340.0, 600.0, -40.0, 80.0];
    for (step, &mx) in marquee_xs.iter().enumerate() {
        let dx = step as f32 * 7.5;
        insts[40].clip = [140.0 + dx, 40.0, 168.0 + dx, 58.0];
        insts[105].clip = if step % 2 == 0 {
            [0.0, 0.0, 0.0, 0.0]
        } else {
            [300.0 + dx, 120.0, 332.0 + dx, 138.0]
        };
        insts[133].rect = [mx, 220.0, 40.0, 20.0];
        insts[250].params[0] = step as f32 * 0.25;
        insts[180].rect = [100.0 + dx, 100.0, 44.0, 30.0];

        let patched = [40u32, 105, 133, 180, 250];
        assert!(
            patch_loop_units(&mut cached, &insts, &patched, size),
            "step {step}: patch_loop_units must succeed"
        );
        let fresh = units(&insts, size).expect("fresh units");
        assert_eq!(
            cached, fresh,
            "step {step}: bit-exact parity with fresh units"
        );
        assert_eq!(
            cached.as_ptr(),
            orig_ptr,
            "in-place patch must not reallocate"
        );
        assert_eq!(cached.capacity(), orig_cap);
    }
}

#[test]
fn patch_loop_units_matches_fresh_units_inside_and_outside_layers() {
    let size = (1280u32, 720u32);
    let mut insts: Vec<Instance> = (0..260usize)
        .map(|i| rect_inst([(i % 20) as f32 * 40.0, (i / 20) as f32 * 30.0, 20.0, 16.0]))
        .collect();

    // Single-block layer at 12..18.
    insts[12] = opacity_layer([40.0, 40.0, 50.0, 40.0]);
    insts[17] = Instance::end_layer();

    // Nested multi-block layer at 50..145 with inner layer at 80..95.
    insts[50] = opacity_layer([100.0, 100.0, 120.0, 80.0]);
    insts[80] = opacity_layer([110.0, 110.0, 40.0, 40.0]);
    insts[95] = Instance::end_layer();
    insts[145] = Instance::end_layer();

    let mut cached = units(&insts, size).expect("initial layered units");

    // 1. Patch non-layer before first layer (O(1) direct index path) and after last layer (binary search).
    insts[4].rect = [500.0, 300.0, 60.0, 24.0];
    insts[200].clip = [10.0, 20.0, 25.0, 30.0];
    assert!(patch_loop_units(&mut cached, &insts, &[4, 200], size));
    assert_eq!(cached, units(&insts, size).unwrap());

    // 2. Expand child strictly inside single-block layer and inside nested multi-block layer.
    insts[14].rect = [900.0, 600.0, 80.0, 40.0];
    insts[85].rect = [1000.0, 620.0, 50.0, 50.0];
    insts[120].rect = [5.0, 5.0, 30.0, 20.0];
    assert!(patch_loop_units(&mut cached, &insts, &[14, 85, 120], size));
    assert_eq!(cached, units(&insts, size).unwrap());

    // 3. Shrink those children back so layer unit bounds contract identically to a fresh scan.
    insts[14].rect = [44.0, 44.0, 12.0, 12.0];
    insts[85].rect = [115.0, 115.0, 10.0, 10.0];
    insts[120].rect = [120.0, 120.0, 14.0, 14.0];
    assert!(patch_loop_units(&mut cached, &insts, &[14, 85, 120], size));
    assert_eq!(cached, units(&insts, size).unwrap());

    // 4. Patch non-layer sitting between the two layers.
    insts[30].rect = [720.0, 410.0, 44.0, 28.0];
    assert!(patch_loop_units(&mut cached, &insts, &[30], size));
    assert_eq!(cached, units(&insts, size).unwrap());
}

#[test]
fn patch_loop_units_rejects_layer_markers_and_structural_mismatches() {
    let size = (640u32, 480u32);
    let mut empty = Units::new();
    assert!(patch_loop_units(&mut empty, &[], &[], size));
    assert!(!patch_loop_units(
        &mut empty,
        &[rect_inst([0.0, 0.0, 10.0, 10.0])],
        &[0],
        size
    ));

    let base = vec![
        rect_inst([0.0, 0.0, 20.0, 20.0]),
        opacity_layer([10.0, 10.0, 50.0, 50.0]),
        opacity_layer([12.0, 12.0, 20.0, 20.0]),
        rect_inst([14.0, 14.0, 10.0, 10.0]),
        Instance::end_layer(),
        Instance::end_layer(),
        rect_inst([80.0, 80.0, 20.0, 20.0]),
    ];

    // Patching a Kind::Layer or Kind::LayerEnd slot itself forces rebuild.
    let mut u = units(&base, size).unwrap();
    assert!(!patch_loop_units(&mut u, &base, &[1], size));
    assert!(!patch_loop_units(&mut u, &base, &[5], size));
    assert!(!patch_loop_units(&mut u, &base, &[2], size));
    assert!(!patch_loop_units(&mut u, &base, &[4], size));

    // Replacing a top-level Kind::Layer or Kind::LayerEnd with a Rect forces rebuild.
    let mut broken_start = base.clone();
    broken_start[1] = rect_inst([10.0, 10.0, 50.0, 50.0]);
    let mut u = units(&base, size).unwrap();
    assert!(!patch_loop_units(&mut u, &broken_start, &[1], size));

    let mut broken_end = base.clone();
    broken_end[5] = rect_inst([10.0, 10.0, 50.0, 50.0]);
    let mut u = units(&base, size).unwrap();
    assert!(!patch_loop_units(&mut u, &broken_end, &[3, 5], size));

    // Replacing a nested Kind::Layer with a Rect unbalances the outer scope -> forces rebuild.
    let mut broken_nested = base.clone();
    broken_nested[2] = rect_inst([12.0, 12.0, 20.0, 20.0]);
    let mut u = units(&base, size).unwrap();
    assert!(!patch_loop_units(&mut u, &broken_nested, &[3], size));

    // Out-of-bounds slot or mismatched length forces rebuild.
    let mut u = units(&base, size).unwrap();
    assert!(!patch_loop_units(&mut u, &base, &[99], size));
    let mut shorter = base.clone();
    shorter.pop();
    assert!(!patch_loop_units(&mut u, &shorter, &[0], size));
}

#[test]
fn loop_units_state_rebuilds_after_bypassed_upload_disarm_and_shared_arc() {
    let size = (640u32, 480u32);
    let key = (42u64, size);
    let mut insts = vec![
        rect_inst([0.0, 0.0, 640.0, 480.0]),
        rect_inst([20.0, 20.0, 30.0, 20.0]),  // slot M (marquee)
        rect_inst([200.0, 20.0, 30.0, 20.0]), // slot S (shimmer)
    ];

    let mut state = LoopUnitsState::default();
    assert!(state.is_none());

    // Frame 1: arm_loop populates PendingUpload, then prepare promotes to Synced.
    let u1_ptr = {
        let u1 = state
            .sync_for_loop(key, &insts, &[2], false, false)
            .expect("frame 1 build");
        assert_eq!(**u1, units(&insts, size).unwrap());
        Arc::as_ptr(u1)
    };
    assert!(state.is_some());
    state.on_prepare(true);
    state.on_frame_ended();

    // Consecutive synced arm_loop patches slot S in place without reallocating the Arc.
    insts[2].clip = [205.0, 20.0, 225.0, 40.0];
    let u1b_ptr = {
        let u1b = state
            .sync_for_loop(key, &insts, &[2], true, false)
            .expect("frame 1b patch");
        assert_eq!(**u1b, units(&insts, size).unwrap());
        Arc::as_ptr(u1b)
    };
    assert_eq!(u1b_ptr, u1_ptr, "synced unique Arc must patch in place");
    state.on_prepare(true);

    // Frame 2 (3-frame bypass scenario): a non-arm_loop upload (whole / dirty_images / pose_arming)
    // moves slot M under the SAME (paint, size) key. on_prepare(false) invalidates sync (recycling capacity).
    insts[1].rect = [210.0, 20.0, 30.0, 20.0];
    state.on_prepare(false);
    assert!(
        state.is_none(),
        "bypassed upload must invalidate loop_units synchronization"
    );

    // Frame 3: arm_loop moves ONLY slot S under the same (paint, size) key.
    // Because sync was invalidated, it rebuilds fresh so slot M gets its Frame 2 bounds (NOT stale Frame 1)!
    insts[2].clip = [208.0, 20.0, 228.0, 40.0];
    let u3 = state
        .sync_for_loop(key, &insts, &[2], true, false)
        .expect("frame 3 rebuild");
    assert_eq!(
        **u3,
        units(&insts, size).unwrap(),
        "slot M must reflect Frame 2 move instead of stale Frame 1 bounds"
    );
    state.on_prepare(true);

    // Shared Arc fallback: holding an Arc::clone prevents in-place mutation and builds a new Arc.
    let shared = match &state {
        LoopUnitsState::Synced { units: arc, .. } => Arc::clone(arc),
        _ => panic!("expected Synced"),
    };
    let shared_snapshot = (*shared).clone();
    insts[2].clip = [212.0, 20.0, 230.0, 40.0];
    let u4 = state
        .sync_for_loop(key, &insts, &[2], true, false)
        .expect("shared Arc fallback");
    assert!(!Arc::ptr_eq(u4, &shared), "shared Arc must not be mutated");
    assert_eq!(*shared, shared_snapshot, "shared clone untouched");
    assert_eq!(**u4, units(&insts, size).unwrap());

    // Un-uploaded PendingUpload retired by on_frame_ended() (recycling capacity) or rebuilt on next arm_loop.
    state.on_frame_ended();
    assert!(
        state.is_none(),
        "abandoned PendingUpload invalidates on frame end"
    );

    // Non-arm_loop prepare arriving even with loop_armed_patch=true while Synced (e.g. arm_cycle)
    // also invalidates sync because state is not PendingUpload.
    let _ = state
        .sync_for_loop(key, &insts, &[2], false, false)
        .expect("seed");
    state.on_prepare(true);
    assert!(state.is_some());
    state.on_prepare(true);
    assert!(
        state.is_none(),
        "Synced + on_prepare must invalidate synchronization"
    );
}

#[test]
fn loop_instance_geom_changed_detects_layer_transforms_and_keeps_opacity_fast_path() {
    let base_rect = rect_inst([10.0, 10.0, 40.0, 30.0]);
    let mut color_rect = base_rect;
    color_rect.fill = [0.9, 0.2, 0.1, 0.8];
    color_rect.border = [2.0, 1.0, 0.0, 1.0];
    color_rect.radii = [4.0; 4];
    color_rect.fade = [1, 2, 3, 4];
    assert!(
        !loop_instance_geom_changed(&base_rect, &color_rect),
        "color/border/radii/fade edits on non-layer rect stay on fast path"
    );

    let base_layer = opacity_layer([20.0, 20.0, 60.0, 40.0]);
    let mut opacity_only = base_layer;
    opacity_only.fill[3] = 0.25;
    assert!(
        !loop_instance_geom_changed(&base_layer, &opacity_only),
        "fill[3] opacity-only layer cycle stays on fast path"
    );

    let turned_layer = base_layer.turned(0.5, [50.0, 40.0]);
    assert!(
        loop_instance_geom_changed(&base_layer, &turned_layer),
        "Kind::Layer border transform (.turned) must mark geom_changed"
    );

    let mut perspective_fill = base_layer;
    perspective_fill.fill[0] = 0.002;
    assert!(
        loop_instance_geom_changed(&base_layer, &perspective_fill),
        "Kind::Layer fill[..3] homography must mark geom_changed"
    );

    // Mirror arm_loop rejecting a .turned(...) Kind::Layer: geom_changed=true invalidates state.
    let size = (320u32, 240u32);
    let key = (7u64, size);
    let insts = vec![
        base_layer,
        rect_inst([24.0, 24.0, 20.0, 20.0]),
        Instance::end_layer(),
    ];
    let mut state = LoopUnitsState::default();
    let _ = state
        .sync_for_loop(key, &insts, &[0], false, false)
        .expect("seed");
    state.on_prepare(true);
    assert!(state.is_some());
    if loop_instance_geom_changed(&base_layer, &turned_layer) {
        state.invalidate();
    }
    assert!(
        state.is_none(),
        "rejected turned Kind::Layer must invalidate cached loop_units"
    );
}

#[test]
fn patch_cached_units_patches_non_layer_edits_inside_has_layer_blocks() {
    let size = (1280u32, 720u32);
    let rects = [[0i32, 0, 120, 90], [880, 480, 1040, 640]];
    let mut insts: Vec<Instance> = (0..512usize)
        .map(|i| rect_inst([(i % 32) as f32 * 36.0, (i / 32) as f32 * 40.0, 20.0, 18.0]))
        .collect();

    // Block 0 (0..64): sibling before (5), complete layer (10..20), sibling after (40).
    insts[10] = opacity_layer([40.0, 40.0, 60.0, 50.0]);
    insts[19] = Instance::end_layer();

    // Block 1 (64..128): nested layer (70..95 with inner 75..85) plus start of multi-block layer (120..220).
    insts[70] = opacity_layer([200.0, 120.0, 80.0, 60.0]);
    insts[75] = opacity_layer([210.0, 130.0, 30.0, 30.0]);
    insts[85] = Instance::end_layer();
    insts[95] = Instance::end_layer();
    insts[120] = opacity_layer([300.0, 200.0, 90.0, 70.0]);
    // Block 3 (192..256): end of multi-block layer at 220 plus non-layer sibling at 235.
    insts[220] = Instance::end_layer();

    let mut scratch = CullScratch::default();
    let mut active = None;
    let mut assert_parity = |scratch: &mut CullScratch,
                             insts: &[Instance],
                             exp_rebuilds: u64,
                             exp_patched: u64,
                             label: &str| {
        let (got_runs, got_layers) = scratch
            .cull_instances(&mut active, insts, size, &rects)
            .expect(label);
        let expected_units = units(insts, size).expect("fresh units");
        let (_, exp_runs, exp_layers) = cull_runs(insts, &expected_units, &rects, &[]);
        assert_eq!(
            scratch.full_rebuilds, exp_rebuilds,
            "{label}: full_rebuilds"
        );
        assert_eq!(
            scratch.patched_blocks, exp_patched,
            "{label}: patched_blocks"
        );
        assert_eq!(scratch.units, expected_units, "{label}: units parity");
        assert_eq!(
            (&*got_runs, got_layers),
            (&*exp_runs, exp_layers),
            "{label}: runs parity"
        );
    };

    // Cold build.
    assert_parity(&mut scratch, &insts, 1, 0, "cold");

    // 1. Non-layer sibling BEFORE layer in has_layer Block 0.
    insts[5].rect = [900.0, 500.0, 40.0, 30.0];
    assert_parity(
        &mut scratch,
        &insts,
        1,
        1,
        "sibling before layer in block 0",
    );

    // 2. Non-layer sibling AFTER layer in has_layer Block 0.
    insts[40].clip = [10.0, 10.0, 24.0, 24.0];
    assert_parity(&mut scratch, &insts, 1, 2, "sibling after layer in block 0");

    // 3. Non-layer child INSIDE layer in has_layer Block 0 (expand then contract).
    insts[14].rect = [920.0, 520.0, 60.0, 50.0];
    assert_parity(
        &mut scratch,
        &insts,
        1,
        3,
        "child expand inside block 0 layer",
    );
    insts[14].rect = [45.0, 45.0, 12.0, 12.0];
    assert_parity(
        &mut scratch,
        &insts,
        1,
        4,
        "child contract inside block 0 layer",
    );

    // 4. Non-layer child inside NESTED layer in has_layer Block 1.
    insts[80].rect = [940.0, 540.0, 30.0, 30.0];
    assert_parity(
        &mut scratch,
        &insts,
        1,
        5,
        "child inside nested layer in block 1",
    );

    // 5. Non-layer sibling after Kind::LayerEnd in has_layer Block 3 (192..256).
    insts[235].rect = [20.0, 20.0, 36.0, 24.0];
    assert_parity(
        &mut scratch,
        &insts,
        1,
        6,
        "sibling after layer_end in block 3",
    );

    // 6. Simultaneous edits in Block 1 and Block 3 inside the same multi-block layer (120..220).
    insts[124].rect = [910.0, 510.0, 32.0, 32.0];
    insts[210].rect = [12.0, 12.0, 28.0, 28.0];
    assert_parity(&mut scratch, &insts, 1, 8, "both ends of multi-block layer");
}

#[test]
fn patch_cached_units_rebuilds_on_layer_marker_edits_in_has_layer_blocks() {
    let size = (800u32, 600u32);
    let rects = [[0i32, 0, 120, 120]];
    let mut insts: Vec<Instance> = (0..256usize)
        .map(|i| rect_inst([(i % 16) as f32 * 40.0, (i / 16) as f32 * 30.0, 20.0, 16.0]))
        .collect();
    insts[70] = opacity_layer([40.0, 40.0, 80.0, 60.0]);
    insts[78] = Instance::end_layer();

    let mut scratch = CullScratch::default();
    let mut active = None;
    scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("cold");
    assert_eq!(scratch.full_rebuilds, 1);

    // 1. Editing Kind::Layer rect triggers rebuild.
    insts[70].rect = [50.0, 50.0, 90.0, 60.0];
    scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("layer rect");
    assert_eq!(scratch.full_rebuilds, 2);
    assert_eq!(scratch.units, units(&insts, size).unwrap());

    // 2. Editing Kind::Layer transform (border) triggers rebuild.
    insts[70] = insts[70].turned(0.35, [80.0, 80.0]);
    scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("layer turned");
    assert_eq!(scratch.full_rebuilds, 3);
    assert_eq!(scratch.units, units(&insts, size).unwrap());

    // 3. Editing Kind::Layer affine transform (uv + border) triggers rebuild.
    insts[70] = opacity_layer([50.0, 50.0, 90.0, 60.0]).affine([1.0, 0.0, 0.0, 1.0, 12.0, 8.0]);
    scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("layer affine");
    assert_eq!(scratch.full_rebuilds, 4);
    assert_eq!(scratch.units, units(&insts, size).unwrap());

    // 4. Adding a nested Kind::Layer/Kind::LayerEnd pair inside the same has_layer block triggers rebuild.
    insts[72] = opacity_layer([52.0, 52.0, 40.0, 30.0]);
    insts[76] = Instance::end_layer();
    scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("nested add");
    assert_eq!(scratch.full_rebuilds, 5);
    assert_eq!(scratch.units, units(&insts, size).unwrap());

    // 5. Moving Kind::LayerEnd inside the same block triggers rebuild.
    insts[76] = rect_inst([56.0, 56.0, 16.0, 16.0]);
    insts[75] = Instance::end_layer();
    scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("layer_end move");
    assert_eq!(scratch.full_rebuilds, 6);
    assert_eq!(scratch.units, units(&insts, size).unwrap());

    // 6. Removing Kind::LayerEnd unbalances the layer -> returns None and invalidates cache.
    insts[78] = rect_inst([60.0, 60.0, 20.0, 20.0]);
    assert!(
        scratch
            .cull_instances(&mut active, &insts, size, &rects)
            .is_none()
    );
    assert!(scratch.units_key.is_none());
}

#[test]
fn prefix_bounded_cull_scratch_skips_certified_leading_blocks_with_exact_parity() {
    let size = (1280u32, 720u32);
    let rects = [[0i32, 0, 120, 90], [880, 480, 1040, 640]];
    let mut insts: Vec<Instance> = (0..512usize)
        .map(|i| rect_inst([(i % 32) as f32 * 36.0, (i / 32) as f32 * 40.0, 20.0, 18.0]))
        .collect();
    // Balanced layer wholly inside leading blocks (10..=20) plus a multi-block layer starting in
    // block 2 (150..=300) whose tail edits in block 4 (256..320).
    insts[10] = opacity_layer([40.0, 40.0, 60.0, 50.0]);
    insts[20] = Instance::end_layer();
    insts[150] = opacity_layer([200.0, 120.0, 80.0, 60.0]);
    insts[300] = Instance::end_layer();

    let mut scratch = CullScratch::default();
    let mut active = None;
    let id_of = |slice: &[Instance]| (slice.as_ptr().addr(), slice.len());

    // Frame 1 (seed): tags CullScratch baseline with stream_gen = 10.
    scratch.set_pending_verified_prefix(0, 10, id_of(&insts), 0);
    let (r0, l0) = scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("seed");
    assert_eq!(scratch.full_rebuilds, 1);
    assert_eq!(scratch.skipped_blocks, 0);
    let exp_units0 = units(&insts, size).expect("exp0");
    let (_, exp_r0, exp_l0) = cull_runs(&insts, &exp_units0, &rects, &[]);
    assert_eq!((&*r0, l0), (&*exp_r0, exp_l0));

    // Frame 2: edit tail instance 400 (block 6) with certified prefix 320 (5 full blocks).
    insts[400].rect = [900.0, 500.0, 42.0, 32.0];
    scratch.set_pending_verified_prefix(10, 11, id_of(&insts), 320);
    let (r1, l1) = scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("skip 5 blocks");
    assert_eq!(scratch.full_rebuilds, 1);
    assert_eq!(scratch.patched_blocks, 1);
    assert_eq!(scratch.skipped_blocks, (320 / UNIT_BLOCK) as u64);
    let exp_units1 = units(&insts, size).expect("exp1");
    let (_, exp_r1, exp_l1) = cull_runs(&insts, &exp_units1, &rects, &[]);
    assert_eq!(scratch.units, exp_units1);
    assert_eq!((&*r1, l1), (&*exp_r1, exp_l1));

    // Frame 3: edit instance 280 inside the multi-block layer (150..=300) with certified prefix
    // 220 (3 full blocks, 0..192 unchanged while layer spans 150..=300).
    insts[280].rect = [910.0, 510.0, 48.0, 36.0];
    scratch.set_pending_verified_prefix(11, 12, id_of(&insts), 220);
    let (r2, l2) = scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("skip 3 blocks across multi-block layer");
    assert_eq!(scratch.full_rebuilds, 1);
    assert_eq!(scratch.patched_blocks, 2);
    assert_eq!(
        scratch.skipped_blocks,
        (320 / UNIT_BLOCK + 220 / UNIT_BLOCK) as u64
    );
    let exp_units2 = units(&insts, size).expect("exp2");
    let (_, exp_r2, exp_l2) = cull_runs(&insts, &exp_units2, &rects, &[]);
    assert_eq!(scratch.units, exp_units2);
    assert_eq!((&*r2, l2), (&*exp_r2, exp_l2));
}

#[test]
fn prefix_bounded_cull_scratch_fails_closed_on_mismatched_baseline_or_untagged_calls() {
    let size = (1280u32, 720u32);
    let rects = [[0i32, 0, 120, 90], [880, 480, 1040, 640]];
    let mut insts: Vec<Instance> = (0..384usize)
        .map(|i| rect_inst([(i % 24) as f32 * 36.0, (i / 24) as f32 * 40.0, 20.0, 18.0]))
        .collect();
    let mut scratch = CullScratch::default();
    let mut active = None;
    let id_of = |slice: &[Instance]| (slice.as_ptr().addr(), slice.len());

    // Seed CullScratch at stream_gen = 20.
    scratch.set_pending_verified_prefix(0, 20, id_of(&insts), 0);
    scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("seed");
    assert_eq!(scratch.full_rebuilds, 1);
    assert_eq!(scratch.skipped_blocks, 0);

    // 1. Intervening whole frame advanced Uploads to stream_gen = 21 and modified block 0, while
    //    CullScratch still caches stream_gen = 20. Passing base_stream_gen = 21 must fail closed
    //    (`skip_blocks == 0`), scan block 0, and patch the change accurately.
    insts[4].rect = [900.0, 500.0, 32.0, 24.0];
    scratch.set_pending_verified_prefix(21, 22, id_of(&insts), 256);
    scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("mismatched base_stream_gen");
    assert_eq!(
        scratch.skipped_blocks, 0,
        "mismatched base_stream_gen must not skip"
    );
    assert_eq!(scratch.patched_blocks, 1);
    assert_eq!(
        scratch.units,
        units(&insts, size).expect("parity after mismatch")
    );

    // 2. Untagged `cull_instances` call clears cached `stream_gen` so a subsequent frame claiming
    //    base_stream_gen = 22 fails closed too.
    insts[12].rect = [910.0, 510.0, 28.0, 20.0];
    scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("untagged");
    assert_eq!(scratch.skipped_blocks, 0);
    assert_eq!(scratch.patched_blocks, 2);

    insts[16].rect = [920.0, 520.0, 24.0, 18.0];
    scratch.set_pending_verified_prefix(22, 23, id_of(&insts), 256);
    scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("after untagged");
    assert_eq!(
        scratch.skipped_blocks, 0,
        "stale stream_gen after untagged call must not skip"
    );
    assert_eq!(scratch.patched_blocks, 3);
    assert_eq!(
        scratch.units,
        units(&insts, size).expect("parity after untagged")
    );

    // 3. Cleared pending prefix (`clear_pending_verified_prefix`) does not skip.
    insts[20].rect = [930.0, 530.0, 20.0, 16.0];
    scratch.set_pending_verified_prefix(23, 24, id_of(&insts), 256);
    scratch.clear_pending_verified_prefix();
    scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("cleared pending");
    assert_eq!(scratch.skipped_blocks, 0);
    assert_eq!(scratch.patched_blocks, 4);
    assert_eq!(
        scratch.units,
        units(&insts, size).expect("parity after clear")
    );

    // 4. Abandoned frame followed by a mismatched-ptr/len call consumes and clears any stale
    //    `pending_prefix`, so a subsequent call on the original mutated buffer cannot resurrect it.
    let other: Vec<Instance> = (0..384usize)
        .map(|i| rect_inst([(i % 24) as f32 * 36.0, (i / 24) as f32 * 40.0, 20.0, 18.0]))
        .collect();
    scratch.set_pending_verified_prefix(0, 30, id_of(&insts), 0);
    scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("re-seed at gen 30");
    assert_eq!(scratch.skipped_blocks, 0);

    // Abandoned frame sets pending_prefix for `insts` (base 30 -> next 31), never culls `insts`,
    // then another slice (`other`) culls (consuming & clearing the stale hint), then `insts` is
    // mutated in place in block 0 (keeping identical ptr & len) and culled directly.
    scratch.set_pending_verified_prefix(30, 31, id_of(&insts), 256);
    scratch
        .cull_instances(&mut active, &other, size, &rects)
        .expect("intervening different slice consumes stale pending_prefix");
    assert_eq!(scratch.skipped_blocks, 0);

    insts[2].rect = [940.0, 540.0, 24.0, 20.0];
    scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("subsequent cull on original slice must not resurrect stale hint");
    assert_eq!(scratch.skipped_blocks, 0);
    assert_eq!(
        scratch.units,
        units(&insts, size).expect("parity after abandoned frame")
    );
}

#[test]
fn cull_scratch_patches_over_half_dirty_blocks_in_place_preserving_skip_prefix() {
    let size = (1280u32, 720u32);
    let rects = [[0i32, 0, 260, 720], [260, 640, 1260, 720]];
    let mut insts: Vec<Instance> = (0..1280usize)
        .map(|i| rect_inst([(i % 32) as f32 * 36.0, (i / 32) as f32 * 16.0, 24.0, 14.0]))
        .collect();
    // Plain inline rectangular clip layer wrapping the scrollport (indices 256..=1279).
    insts[256] = Instance::begin_layer([260.0, 48.0, 1000.0, 652.0], [260.0, 48.0, 1260.0, 700.0], LayerSpec::default());
    insts[1279] = Instance::end_layer();

    let mut scratch = CullScratch::default();
    let mut active = None;
    let id_of = |slice: &[Instance]| (slice.as_ptr().addr(), slice.len());

    scratch.set_pending_verified_prefix(0, 100, id_of(&insts), 0);
    let _ = scratch.cull_instances(&mut active, &insts, size, &rects).expect("seed");
    assert_eq!(scratch.full_rebuilds, 1);

    // Shift > 60% of blocks (13 of 20 blocks: indices 320..1152) while preserving [0..5) blocks.
    for inst in &mut insts[320..1152] {
        inst.rect[1] -= 24.0;
    }
    scratch.set_pending_verified_prefix(100, 101, id_of(&insts), 320);
    let (got_runs, got_layers) = scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("in-place >50% dirty patch");
    assert_eq!(scratch.full_rebuilds, 1, "must patch >50% dirty blocks without full rebuild");
    assert_eq!(scratch.patched_blocks, 13);
    assert_eq!(scratch.skipped_blocks, 5);
    let exp_units = units(&insts, size).expect("fresh units");
    let (_, exp_runs, exp_layers) = cull_runs(&insts, &exp_units, &rects, &[]);
    assert_eq!(scratch.units, exp_units);
    assert_eq!((&*got_runs, got_layers), (&*exp_runs, exp_layers));
}

#[test]
fn cull_scratch_length_change_retains_certified_prefix_without_full_rebuild() {
    let size = (1280u32, 720u32);
    let rects = [[0i32, 0, 260, 720], [260, 600, 1260, 720]];
    let mut insts: Vec<Instance> = (0..1280usize)
        .map(|i| rect_inst([(i % 32) as f32 * 36.0, (i / 32) as f32 * 16.0, 24.0, 14.0]))
        .collect();
    // Closed opacity layer in sidebar prefix (block 0) + open plain inline clip layer crossing skip_blocks (256..).
    insts[12] = opacity_layer([16.0, 16.0, 80.0, 60.0]);
    insts[24] = Instance::end_layer();
    insts[256] = Instance::begin_layer([260.0, 48.0, 1000.0, 652.0], [260.0, 48.0, 1260.0, 700.0], LayerSpec::default());
    insts[1279] = Instance::end_layer();

    let mut scratch = CullScratch::default();
    let mut active = None;
    let id_of = |slice: &[Instance]| (slice.as_ptr().addr(), slice.len());

    scratch.set_pending_verified_prefix(0, 200, id_of(&insts), 0);
    let _ = scratch.cull_instances(&mut active, &insts, size, &rects).expect("seed");
    assert_eq!(scratch.full_rebuilds, 1);

    // Grow stream (+48 instances inside open plain scrollport layer) with certified prefix 320 (5 blocks).
    insts.pop(); // remove old LayerEnd
    for k in 0..48usize {
        insts.push(rect_inst([280.0 + (k % 16) as f32 * 24.0, 620.0 + (k / 16) as f32 * 18.0, 20.0, 14.0]));
    }
    insts.push(Instance::end_layer());
    let shift_end = insts.len() - 1;
    for inst in &mut insts[320..shift_end] {
        inst.rect[1] -= 18.0;
    }
    scratch.set_pending_verified_prefix(200, 201, id_of(&insts), 320);
    let (got_grow, grow_layers) = scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("grow retaining prefix");
    assert_eq!(scratch.full_rebuilds, 1, "length grow with certified prefix must not full-rebuild from 0");
    assert_eq!(scratch.skipped_blocks, 5);
    let exp_grow_units = units(&insts, size).expect("fresh grow units");
    let (_, exp_grow_runs, exp_grow_layers) = cull_runs(&insts, &exp_grow_units, &rects, &[]);
    assert_eq!(scratch.units, exp_grow_units);
    assert_eq!((&*got_grow, grow_layers), (&*exp_grow_runs, exp_grow_layers));

    // Shrink stream back (-80 instances) while retaining the same certified prefix 320 (5 blocks).
    insts.truncate(1247);
    insts.push(Instance::end_layer());
    scratch.set_pending_verified_prefix(201, 202, id_of(&insts), 320);
    let (got_shrink, shrink_layers) = scratch
        .cull_instances(&mut active, &insts, size, &rects)
        .expect("shrink retaining prefix");
    assert_eq!(scratch.full_rebuilds, 1, "length shrink with certified prefix must not full-rebuild from 0");
    assert_eq!(scratch.skipped_blocks, 10);
    let exp_shrink_units = units(&insts, size).expect("fresh shrink units");
    let (_, exp_shrink_runs, exp_shrink_layers) = cull_runs(&insts, &exp_shrink_units, &rects, &[]);
    assert_eq!(scratch.units, exp_shrink_units);
    assert_eq!((&*got_shrink, shrink_layers), (&*exp_shrink_runs, exp_shrink_layers));
}