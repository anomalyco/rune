//! Unit tests for plain inline `Kind::Layer` interior culling, balanced run boundaries,
//! `layers_reached` filtering, and incremental `CullScratch` parity.

#![forbid(unsafe_code)]

use bytemuck::Zeroable;

use super::super::bounds::is_plain_inline_layer;
use super::super::*;
use crate::{
    Blend, BlendMode, ClipCurve, KIND_RECT, LAYER_AFFINE_PARAM, LAYER_DROP_SHADOW_PARAM,
    LAYER_FADE_STOPS_PARAM, LAYER_MASK_PARAM, LAYER_MOTION_BLUR_PARAM, LAYER_PERSPECTIVE_PARAM,
    LAYER_SCROLL_FADE_BLUR_PARAM, LAYER_SHADER_PARAM, LayerSpec, NO_CLIP,
};

fn rect_inst(rect: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill: [0.3, 0.5, 0.7, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip,
        ..Zeroable::zeroed()
    }
}

fn plain_inline_layer(bounds: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance::begin_layer(bounds, clip, LayerSpec::default())
}

fn opacity_layer(bounds: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance::begin_layer(
        bounds,
        clip,
        LayerSpec {
            opacity: 0.65,
            ..Default::default()
        },
    )
}

#[test]
fn is_plain_inline_layer_distinguishes_plain_scissor_from_isolated_layers() {
    assert!(is_plain_inline_layer(&plain_inline_layer(
        [0.0, 0.0, 800.0, 600.0],
        NO_CLIP,
    )));
    assert!(is_plain_inline_layer(&plain_inline_layer(
        [0.0, 50.0, 800.0, 550.0],
        [0.0, 50.0, 800.0, 600.0],
    )));

    // Non-layer primitives are never inline layers.
    assert!(!is_plain_inline_layer(&rect_inst(
        [0.0, 0.0, 40.0, 40.0],
        NO_CLIP,
    )));
    assert!(!is_plain_inline_layer(&Instance::end_layer()));

    // Opacity, blur, blend, blend mode, rounded clip, edge fade, fractional/empty clip.
    assert!(!is_plain_inline_layer(&opacity_layer(
        [0.0, 0.0, 100.0, 100.0],
        NO_CLIP,
    )));
    assert!(!is_plain_inline_layer(&Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        NO_CLIP,
        LayerSpec {
            blur: 4.0,
            ..Default::default()
        },
    )));
    assert!(!is_plain_inline_layer(&Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        NO_CLIP,
        LayerSpec {
            blend: Blend::PlusLighter,
            ..Default::default()
        },
    )));
    assert!(!is_plain_inline_layer(
        &plain_inline_layer([0.0, 0.0, 100.0, 100.0], NO_CLIP).with_blend_mode(BlendMode::Multiply)
    ));
    assert!(!is_plain_inline_layer(
        &plain_inline_layer([0.0, 0.0, 100.0, 100.0], NO_CLIP).with_blend_mode(BlendMode::SrcIn)
    ));
    assert!(!is_plain_inline_layer(
        &plain_inline_layer([0.0, 0.0, 100.0, 100.0], NO_CLIP).isolated()
    ));
    assert!(!is_plain_inline_layer(&Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        [0.0, 0.0, 100.0, 100.0],
        LayerSpec {
            clip_radius: 8.0,
            clip_curve: ClipCurve::Circular,
            ..Default::default()
        },
    )));
    let mut edge_fade = plain_inline_layer([0.0, 0.0, 100.0, 100.0], [0.0, 0.0, 100.0, 100.0]);
    edge_fade.fade[0] = 12;
    assert!(!is_plain_inline_layer(&edge_fade));
    assert!(!is_plain_inline_layer(&plain_inline_layer(
        [0.0, 0.0, 100.0, 100.0],
        [0.5, 0.0, 100.0, 100.0],
    )));
    assert!(!is_plain_inline_layer(&plain_inline_layer(
        [0.0, 0.0, 100.0, 100.0],
        [50.0, 50.0, 50.0, 100.0],
    )));

    // Rotation, cutout hole, and every non-zero params[3] sentinel.
    assert!(!is_plain_inline_layer(
        &plain_inline_layer([0.0, 0.0, 100.0, 100.0], NO_CLIP).turned(0.25, [50.0, 50.0])
    ));
    let mut cutout = plain_inline_layer([0.0, 0.0, 100.0, 100.0], NO_CLIP);
    cutout.radii = [50.0, 50.0, 10.0, 12.0];
    assert!(!is_plain_inline_layer(&cutout));

    for sentinel in [
        1.0,
        LAYER_SHADER_PARAM,
        LAYER_AFFINE_PARAM,
        LAYER_MASK_PARAM,
        LAYER_PERSPECTIVE_PARAM,
        LAYER_MOTION_BLUR_PARAM,
        LAYER_SCROLL_FADE_BLUR_PARAM,
        LAYER_DROP_SHADOW_PARAM,
        LAYER_FADE_STOPS_PARAM,
    ] {
        let mut tagged = plain_inline_layer([0.0, 0.0, 100.0, 100.0], NO_CLIP);
        tagged.params[3] = sentinel;
        assert!(
            !is_plain_inline_layer(&tagged),
            "sentinel params[3]={sentinel} must not be plain inline",
        );
    }
}

#[test]
fn plain_inline_scrollpane_interior_culling_skips_disjoint_children_and_keeps_balanced_runs() {
    let size = (1000u32, 800u32);
    let scroll_clip = [0.0, 50.0, 800.0, 600.0];
    let mut insts = Vec::new();
    // 0: background before scrollpane.
    insts.push(rect_inst([850.0, 0.0, 100.0, 40.0], NO_CLIP));
    // 1: plain inline scrollpane begin.
    let scroll_begin = insts.len() as u32;
    insts.push(plain_inline_layer([0.0, 50.0, 800.0, 550.0], scroll_clip));
    // 2..=31: 30 spaced rows inside the scrollpane (y = 60, 78, ...).
    let mut row_indices = Vec::new();
    for r in 0..30usize {
        let y = 60.0 + r as f32 * 18.0;
        row_indices.push(insts.len() as u32);
        insts.push(rect_inst([20.0, y, 200.0, 12.0], scroll_clip));
    }
    // Nested plain inline card on the right half (x = 400..780, y = 100..220).
    let card_begin = insts.len() as u32;
    insts.push(plain_inline_layer(
        [400.0, 100.0, 380.0, 120.0],
        [400.0, 100.0, 780.0, 220.0],
    ));
    let card_child_inside = insts.len() as u32;
    insts.push(rect_inst([420.0, 120.0, 60.0, 20.0], NO_CLIP));
    // Child whose own clip is NO_CLIP but sits outside the parent card's clip (must be culled).
    insts.push(rect_inst([20.0, 60.0, 200.0, 12.0], NO_CLIP));
    let card_end = insts.len() as u32;
    insts.push(Instance::end_layer());
    // Nested non-inline opacity badge inside the scrollpane (x = 500..560, y = 400..440).
    let badge_begin = insts.len() as u32;
    insts.push(opacity_layer([500.0, 400.0, 60.0, 40.0], scroll_clip));
    insts.push(rect_inst([500.0, 400.0, 60.0, 40.0], scroll_clip));
    let badge_end = insts.len() as u32;
    insts.push(Instance::end_layer());
    // Scrollpane end.
    let scroll_end = insts.len() as u32;
    insts.push(Instance::end_layer());
    // Footer outside scrollpane, right after scroll_end.
    let footer_idx = insts.len() as u32;
    insts.push(rect_inst([20.0, 620.0, 200.0, 20.0], NO_CLIP));

    let u = units(&insts, size).expect("balanced units");
    // Plain inline scrollpane & card must emit fine-grained interior units rather than collapsing.
    assert!(
        u.len() > 30,
        "plain inline scopes must emit per-child units, got {}",
        u.len(),
    );
    // Nested non-inline opacity badge stays one indivisible collapsed unit.
    assert!(
        u.iter()
            .any(|(r, _)| *r == (badge_begin..badge_end + 1)),
        "non-inline badge must stay collapsed as one unit",
    );

    // 1. Single damage rect hitting only row 0 (y = 60..72): must cull all other rows, the
    //    disjoint nested card (including its unclipped child!), and the disjoint opacity badge.
    let row0 = row_indices[0];
    let (_, runs_single, layers_single) =
        cull_runs(&insts, &u, &[[18, 58, 222, 74]], &[scroll_begin, card_end]);
    assert!(
        !layers_single,
        "hitting only plain inline scrollpane interior must not set layers_reached",
    );
    assert_eq!(runs_single.as_slice(), &[vec![row0..row0 + 1]]);

    // 2. Multi-rect path (`cull_runs_chunk`): rect 0 hits row 0 + footer (must NOT bridge across
    //    `scroll_end`), rect 1 hits card's interior child.
    let (_, runs_multi, layers_multi) = cull_runs(
        &insts,
        &u,
        &[[18, 58, 222, 74], [418, 118, 482, 142], [18, 618, 222, 642]],
        &[],
    );
    assert!(!layers_multi, "only plain inline scopes reached");
    assert_eq!(runs_multi[0], vec![row0..row0 + 1]);
    assert_eq!(runs_multi[1], vec![card_child_inside..card_child_inside + 1]);
    assert_eq!(runs_multi[2], vec![footer_idx..footer_idx + 1]);

    // Verify no emitted run ever contains an unmatched plain inline Layer or LayerEnd marker.
    for rect_runs in runs_multi.iter() {
        for run in rect_runs {
            for idx in run.clone() {
                assert!(
                    !matches!(
                        insts[idx as usize].kind(),
                        Some(Kind::Layer | Kind::LayerEnd)
                    ),
                    "plain inline marker {idx} leaked into run {run:?}",
                );
            }
        }
    }

    // 3. Damage rect hitting the nested non-inline opacity badge sets `layers_reached = true`
    //    and emits the complete balanced `badge_begin..badge_end + 1` scope.
    let (_, runs_badge, layers_badge) = cull_runs(&insts, &u, &[[498, 398, 562, 442]], &[]);
    assert!(layers_badge, "non-inline opacity badge must set layers_reached");
    assert_eq!(runs_badge[0], vec![badge_begin..badge_end + 1]);

    // 4. Unclosed plain inline layer still fails with Err("open layer").
    let unclosed = [
        plain_inline_layer([0.0, 0.0, 200.0, 200.0], [0.0, 0.0, 200.0, 200.0]),
        rect_inst([10.0, 10.0, 40.0, 40.0], NO_CLIP),
    ];
    let mut scratch = Units::new();
    assert_eq!(units_into(&unclosed, size, &mut scratch), Err("open layer"));
    assert!(scratch.is_empty());

    // Silence unused-variable lint on `scroll_end` / `card_begin` (verified via marker check).
    assert!(scroll_begin < card_begin && card_end < scroll_end);
}

#[test]
fn patch_cached_unit_blocks_preserves_parity_for_plain_inline_layers() {
    let size = (800u32, 600u32);
    let rects = [[0i32, 0, 120, 120], [400, 200, 520, 320]];
    let mut insts: Vec<Instance> = (0..160usize)
        .map(|i| rect_inst([(i % 16) as f32 * 40.0, (i / 16) as f32 * 30.0, 18.0, 14.0], NO_CLIP))
        .collect();
    insts[10] = plain_inline_layer([0.0, 0.0, 600.0, 400.0], [0.0, 0.0, 600.0, 400.0]);
    insts[90] = Instance::end_layer();

    let mut scratch = CullScratch::default();
    let mut active = None;
    let (r0, l0) = scratch.cull_instances(&mut active, &insts, size, &rects).unwrap();
    let fresh0 = units(&insts, size).unwrap();
    let (_, exp_r0, exp_l0) = cull_runs(&insts, &fresh0, &rects, &[]);
    assert_eq!(scratch.units, fresh0);
    assert_eq!((&*r0, l0), (&*exp_r0, exp_l0));
    assert!(!l0);

    // Move an interior child inside the same block as the plain inline Layer marker: patches in
    // place with exact unit and run parity.
    insts[20].rect = [420.0, 220.0, 30.0, 24.0];
    let (r1, l1) = scratch.cull_instances(&mut active, &insts, size, &rects).unwrap();
    let fresh1 = units(&insts, size).unwrap();
    let (_, exp_r1, exp_l1) = cull_runs(&insts, &fresh1, &rects, &[]);
    assert_eq!(scratch.units, fresh1);
    assert_eq!((&*r1, l1), (&*exp_r1, exp_l1));
    assert!(!l1);

    // Switching the plain inline Layer to opacity < 1.0 triggers a rebuild and collapses it.
    insts[10].fill[3] = 0.5;
    let (r2, l2) = scratch.cull_instances(&mut active, &insts, size, &rects).unwrap();
    let fresh2 = units(&insts, size).unwrap();
    let (_, exp_r2, exp_l2) = cull_runs(&insts, &fresh2, &rects, &[]);
    assert_eq!(scratch.units, fresh2);
    assert_eq!((&*r2, l2), (&*exp_r2, exp_l2));
    assert!(l2);
}

#[test]
fn inline_layer_transitions_invalidate_cull_scratch_and_loop_units() {
    let size = (800u32, 600u32);
    let outer_clip = [0.0, 0.0, 600.0, 400.0];
    let hit_child_rect = [[18i32, 18, 62, 42]];
    let hit_nested_offscreen_rect = [[418i32, 218, 482, 262]];

    // Outer plain inline layer (index 1..=7) containing a plain child (index 2) and a disjoint
    // nested offscreen blurred layer (indices 3..=5).
    let mut insts = vec![
        rect_inst([700.0, 500.0, 40.0, 40.0], NO_CLIP),
        plain_inline_layer([0.0, 0.0, 600.0, 400.0], outer_clip),
        rect_inst([20.0, 20.0, 40.0, 20.0], outer_clip),
        Instance::begin_layer(
            [420.0, 220.0, 60.0, 40.0],
            outer_clip,
            LayerSpec { blur: 4.0, ..Default::default() },
        ),
        rect_inst([420.0, 220.0, 60.0, 40.0], outer_clip),
        Instance::end_layer(),
        rect_inst([200.0, 200.0, 30.0, 20.0], outer_clip),
        Instance::end_layer(),
    ];

    // 1. Seed CullScratch and LoopUnitsState with outer layer plain inline (opacity == 1.0).
    let mut scratch = CullScratch::default();
    let mut active = None;
    let mut loop_state = LoopUnitsState::default();
    let key = (11u64, size);

    let (r_plain, l_plain) = scratch
        .cull_instances(&mut active, &insts, size, &hit_child_rect)
        .expect("seed plain");
    assert_eq!(scratch.full_rebuilds, 1);
    assert!(!l_plain, "plain inline outer with disjoint blurred child must not set layers_reached");
    assert_eq!(r_plain[0], vec![2..3]);

    {
        let u = loop_state
            .sync_for_loop(key, &insts, &[1], false, false)
            .expect("seed loop_units");
        assert_eq!(**u, units(&insts, size).unwrap());
    }
    loop_state.on_prepare(true);

    // 2. Opacity 1.0 -> 0.5 transition: must mark loop_instance_geom_changed, rebuild LoopUnitsState,
    //    invalidate CullScratch, collapse the outer scope (including its nested blurred child), and
    //    set layers_reached = true.
    let prev_outer = insts[1];
    insts[1].fill[3] = 0.5;
    assert!(
        loop_instance_geom_changed(&prev_outer, &insts[1]),
        "1.0 -> 0.5 opacity transition on Kind::Layer must mark geom_changed",
    );
    {
        let u = loop_state
            .sync_for_loop(key, &insts, &[1], true, true)
            .expect("rebuild collapsed");
        let fresh = units(&insts, size).unwrap();
        assert_eq!(**u, fresh);
        let (_, runs, has_layer) = cull_runs(&insts, u, &hit_child_rect, &[]);
        assert!(has_layer);
        assert_eq!(runs[0], vec![1..8]);
    }
    loop_state.on_prepare(true);

    let (r_faded, l_faded) = scratch
        .cull_instances(&mut active, &insts, size, &hit_child_rect)
        .expect("cull faded");
    assert_eq!(scratch.full_rebuilds, 2, "1.0 -> 0.5 must rebuild CullScratch units");
    assert!(l_faded);
    assert_eq!(r_faded[0], vec![1..8]);

    // Strictly non-inline opacity-only tick (0.5 -> 0.25) keeps loop_instance_geom_changed == false.
    let mid_outer = insts[1];
    insts[1].fill[3] = 0.25;
    assert!(
        !loop_instance_geom_changed(&mid_outer, &insts[1]),
        "strictly non-inline 0.5 -> 0.25 opacity tick stays on fast path",
    );

    // 3. Opacity 0.25 -> 1.0 transition back to plain inline: must rebuild both caches back to
    //    fine-grained interior units while keeping nested blurred child (3..6) collapsed.
    let faded_outer = insts[1];
    insts[1].fill[3] = 1.0;
    assert!(
        loop_instance_geom_changed(&faded_outer, &insts[1]),
        "0.25 -> 1.0 opacity transition on Kind::Layer must mark geom_changed",
    );
    {
        let u = loop_state
            .sync_for_loop(key, &insts, &[1], true, true)
            .expect("rebuild expanded");
        assert_eq!(**u, units(&insts, size).unwrap());
        let (_, runs_child, has_layer_child) = cull_runs(&insts, u, &hit_child_rect, &[]);
        assert!(!has_layer_child);
        assert_eq!(runs_child[0], vec![2..3]);
        let (_, runs_blur, has_layer_blur) = cull_runs(&insts, u, &hit_nested_offscreen_rect, &[]);
        assert!(has_layer_blur, "nested blurred child must still trigger layers_reached");
        assert_eq!(runs_blur[0], vec![3..6]);
    }
    loop_state.on_prepare(true);

    let (r_back, l_back) = scratch
        .cull_instances(&mut active, &insts, size, &hit_child_rect)
        .expect("cull back to plain");
    assert_eq!(scratch.full_rebuilds, 3, "0.25 -> 1.0 must rebuild CullScratch units");
    assert!(!l_back);
    assert_eq!(r_back[0], vec![2..3]);

    // 4. Plain -> rounded clip (`fade[3]` only, same rect/params/uv/clip/fill/border): must mark
    //    loop_instance_geom_changed AND invalidate hash_block_geom / hash_block_layers in CullScratch!
    let plain_before_round = insts[1];
    insts[1].round_clip(8.0, ClipCurve::Circular);
    assert!(
        loop_instance_geom_changed(&plain_before_round, &insts[1]),
        "plain -> rounded clip on Kind::Layer must mark geom_changed",
    );
    let (r_round, l_round) = scratch
        .cull_instances(&mut active, &insts, size, &hit_child_rect)
        .expect("cull rounded");
    assert_eq!(scratch.full_rebuilds, 4, "plain -> rounded clip must rebuild CullScratch units");
    assert_eq!(scratch.units, units(&insts, size).unwrap());
    assert!(l_round);
    assert_eq!(r_round[0], vec![1..8]);

    // 5. Rounded clip -> plain -> cutout hole (`radii[3]` only): must also rebuild cleanly.
    insts[1].fade = [0; 4];
    let _ = scratch
        .cull_instances(&mut active, &insts, size, &hit_child_rect)
        .expect("cull plain again");
    assert_eq!(scratch.full_rebuilds, 5);
    let plain_before_cutout = insts[1];
    insts[1].radii = [100.0, 100.0, 10.0, 12.0];
    assert!(
        loop_instance_geom_changed(&plain_before_cutout, &insts[1]),
        "plain -> cutout hole on Kind::Layer must mark geom_changed",
    );
    let (r_cutout, l_cutout) = scratch
        .cull_instances(&mut active, &insts, size, &hit_child_rect)
        .expect("cull cutout");
    assert_eq!(scratch.full_rebuilds, 6, "plain -> cutout hole must rebuild CullScratch units");
    assert_eq!(scratch.units, units(&insts, size).unwrap());
    assert!(l_cutout);
    assert_eq!(r_cutout[0], vec![1..8]);
}

#[test]
fn plain_outer_layer_scoping_blend_mode_child_collapses_into_one_cull_unit() {
    let size = (400, 300);
    let insts = vec![
        rect_inst([0.0, 0.0, 400.0, 300.0], NO_CLIP),
        plain_inline_layer([40.0, 40.0, 200.0, 80.0], [40.0, 40.0, 240.0, 120.0]),
        rect_inst([40.0, 40.0, 60.0, 80.0], NO_CLIP),
        plain_inline_layer([40.0, 40.0, 200.0, 80.0], NO_CLIP).with_blend_mode(BlendMode::SrcIn),
        rect_inst([40.0, 40.0, 200.0, 80.0], NO_CLIP),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    let got = units(&insts, size).expect("valid nested units");
    assert_eq!(got.len(), 2, "outer plain layer scoping SrcIn must collapse into one unit");
    assert_eq!(got[0].0, 0..1);
    assert_eq!(got[1].0, 1..7);

    let mut scratch = CullScratch::default();
    let mut active = None;
    let (runs, has_layer) = scratch
        .cull_instances(&mut active, &insts, size, &[[50, 50, 90, 90]])
        .expect("cull");
    assert!(has_layer, "collapsed outer layer must mark layers_reached");
    assert_eq!(runs[0], vec![0..7]);
}

#[test]
fn patch_cached_unit_blocks_skips_interior_and_suffix_clean_spans_and_hashes_straddling() {
    use crate::upload::prefix::{UploadCleanSpan, UploadCleanSpans};

    let size = (1280u32, 720u32);
    let rects = [[0i32, 0, 200, 160], [600, 300, 900, 520]];
    // 540 instances = 8 full 64-instance blocks [0..512) + 1 tail block [512..540).
    let mut insts: Vec<Instance> = (0..540usize)
        .map(|i| rect_inst([(i % 30) as f32 * 40.0, (i / 30) as f32 * 36.0, 20.0, 16.0], NO_CLIP))
        .collect();
    let id_of = |s: &[Instance]| (s.as_ptr().addr(), s.len());

    let mut scratch = CullScratch::default();
    let mut active = None;
    scratch.set_pending_verified_prefix(0, 40, id_of(&insts), 0);
    let _ = scratch.cull_instances(&mut active, &insts, size, &rects).expect("seed");
    assert_eq!(scratch.full_rebuilds, 1);

    // Prefix [0..10) covers 0 blocks; interior [100..270) contains blocks 2 [128..192) and
    // 3 [192..256) (straddling blocks 1 and 4); suffix [400..540) contains block 7 [448..512)
    // and tail block 8 [512..540) (straddling block 6). Total skipped: 4 blocks.
    insts[10].rect = [20.0, 20.0, 28.0, 24.0]; // block 0 (uncontained prefix edge)
    insts[80].rect = [640.0, 320.0, 28.0, 24.0]; // block 1 (straddles left of [100..270))
    insts[290].rect = [680.0, 340.0, 28.0, 24.0]; // block 4 (straddles right of [100..270))
    insts[390].rect = [720.0, 360.0, 28.0, 24.0]; // block 6 (straddles left of [400..540))
    let spans = UploadCleanSpans::from_edges_and_spans(10, &[UploadCleanSpan::new(100, 270)], 140, 540, true);
    scratch.set_pending_verified_ranges(40, 41, id_of(&insts), spans);
    let (r1, l1) = scratch.cull_instances(&mut active, &insts, size, &rects).expect("patch spans");
    assert_eq!(scratch.full_rebuilds, 1);
    assert_eq!(scratch.skipped_blocks, 4);
    assert_eq!(scratch.patched_blocks, 4);
    let exp1 = units(&insts, size).expect("exp1");
    let (_, exp_r1, exp_l1) = cull_runs(&insts, &exp1, &rects, &[]);
    assert_eq!(scratch.units, exp1);
    assert_eq!((&*r1, l1), (&*exp_r1, exp_l1));

    // Tail block [512..540) stops 1 instance short of containment in [400..539): must still hash!
    insts[539].rect = [760.0, 380.0, 22.0, 18.0];
    let partial_tail = UploadCleanSpans::from_edges_and_spans(0, &[UploadCleanSpan::new(400, 539)], 0, 540, true);
    scratch.set_pending_verified_ranges(41, 42, id_of(&insts), partial_tail);
    let _ = scratch.cull_instances(&mut active, &insts, size, &rects).expect("partial tail");
    assert_eq!(scratch.skipped_blocks, 5, "only block 7 [448..512) is completely contained");
    assert_eq!(scratch.patched_blocks, 5);
    assert_eq!(scratch.units, units(&insts, size).expect("exp2"));

    // Stale base_stream_gen fails closed: skips 0 blocks and catches mutation inside block 2.
    insts[150].rect = [40.0, 40.0, 30.0, 24.0];
    scratch.set_pending_verified_ranges(999, 43, id_of(&insts), spans);
    let _ = scratch.cull_instances(&mut active, &insts, size, &rects).expect("stale gen");
    assert_eq!(scratch.skipped_blocks, 5);
    assert_eq!(scratch.patched_blocks, 6);
    assert_eq!(scratch.units, units(&insts, size).expect("exp3"));

    // Length change retains only the certified leading prefix (2 blocks), ignoring interior spans.
    let mut grown = insts.clone();
    grown.extend((0..20usize).map(|k| rect_inst([k as f32 * 10.0, 500.0, 8.0, 8.0], NO_CLIP)));
    grown[200].rect = [800.0, 400.0, 18.0, 14.0];
    let grown_spans = UploadCleanSpans::from_edges_and_spans(
        2 * UNIT_BLOCK,
        &[UploadCleanSpan::new(192, 320)],
        0,
        grown.len(),
        false,
    );
    scratch.set_pending_verified_ranges(43, 44, id_of(&grown), grown_spans);
    let _ = scratch.cull_instances(&mut active, &grown, size, &rects).expect("grown");
    assert_eq!(scratch.full_rebuilds, 1);
    assert_eq!(scratch.skipped_blocks, 7);
    assert_eq!(scratch.units, units(&grown, size).expect("exp4"));
}
