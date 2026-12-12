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
