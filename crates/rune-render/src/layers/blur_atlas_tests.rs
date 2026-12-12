use bytemuck::Zeroable;
use rune_core::{Blend, BlendMode};

use super::super::cutout::InlineCutout;
use super::super::plan::{Layer, Planned};
use super::gpu::quads_bytes_eq_3;
use super::plan::has_blur_atlas_candidate;
use super::{
    ActiveAtlasTile, BlurAtlasQuad, BlurAtlasState, BlurCompositeSource, BlurTier, CaptureCmd,
    PackInput,
};
use crate::{BatchBind, Instance, NO_CLIP};

fn make_layer(planned: Planned, blur: f32) -> Layer {
    Layer {
        begin: 0,
        end: 2,
        parent: None,
        edges: [0.0, 0.0, 64.0, 64.0],
        vis: [0.0, 0.0, 64.0, 64.0],
        clip: NO_CLIP,
        limit: NO_CLIP,
        fade: [0; 4],
        opacity: 1.0,
        blend: Blend::SourceOver,
        blend_mode: BlendMode::Normal,
        isolated: false,
        blur,
        blur_atlas: false,
        shader: None,
        mask: None,
        motion_blur: None,
        motion_blur_reach: [0.0; 2],
        scroll_fade_blur: None,
        drop_shadow: None,
        drop_shadow_reach: [0.0; 4],
        fade_stops: None,
        support: 0.0,
        cache: None,
        cached_hit: false,
        planned,
        turn: None,
        free: false,
        hw_bilinear: false,
        frame: [0.0, 0.0, 64.0, 64.0],
        hole: [0.0; 4],
        inline_cutout: InlineCutout::None,
    }
}

fn quad(seed: f32) -> BlurAtlasQuad {
    BlurAtlasQuad {
        dst_rect: [seed, seed + 1.0, seed + 2.0, seed + 3.0],
        src_rect: [seed + 4.0, seed + 5.0, seed + 6.0, seed + 7.0],
        taps0: [seed + 8.0, seed + 9.0, seed + 10.0, seed + 11.0],
        taps1: [seed + 12.0, seed + 13.0, seed + 14.0, seed + 15.0],
        taps2: [seed + 16.0, seed + 17.0, seed + 18.0, seed + 19.0],
    }
}

#[test]
fn fast_exit_skips_when_no_cohort_and_no_positive_finite_inline_blur() {
    // Empty plan without a cohort exits immediately; a live/decaying cohort stays active.
    assert!(!has_blur_atlas_candidate(&[], false));
    assert!(has_blur_atlas_candidate(&[], true));

    // Zero, negative, NaN, infinite, and non-inline blurred layers never trigger blur-atlas work.
    let ineligible = [
        make_layer(Planned::Inline, 0.0),
        make_layer(Planned::Inline, -0.0),
        make_layer(Planned::Inline, -3.5),
        make_layer(Planned::Inline, f32::NAN),
        make_layer(Planned::Inline, f32::INFINITY),
        make_layer(Planned::Inline, f32::NEG_INFINITY),
        make_layer(Planned::Hidden, 6.0),
        make_layer(Planned::Covered, 6.0),
    ];
    assert!(!has_blur_atlas_candidate(&ineligible, false));
    assert!(has_blur_atlas_candidate(&ineligible, true));

    // Any positive finite inline blur wakes the planner.
    let mut with_blur = ineligible.to_vec();
    with_blur.push(make_layer(Planned::Inline, 0.5));
    assert!(has_blur_atlas_candidate(&with_blur, false));
}

#[test]
fn quads_bytes_eq_3_matches_three_slices_and_detects_every_mismatch() {
    // Empty equality.
    assert!(quads_bytes_eq_3(&[], &[], &[], &[]));
    assert!(!quads_bytes_eq_3(&[quad(0.0)], &[], &[], &[]));

    let pre = [quad(1.0), quad(2.0)];
    let h = [quad(10.0), quad(20.0)];
    let v = [quad(100.0), quad(200.0)];
    let mut cached = Vec::with_capacity(6);
    cached.extend_from_slice(&pre);
    cached.extend_from_slice(&h);
    cached.extend_from_slice(&v);

    assert!(quads_bytes_eq_3(&cached, &pre, &h, &v));

    // Length mismatches in any position fail.
    assert!(!quads_bytes_eq_3(&cached[..5], &pre, &h, &v));
    assert!(!quads_bytes_eq_3(&cached, &pre[..1], &h, &v));
    assert!(!quads_bytes_eq_3(&cached, &pre, &h, &v[..1]));

    // Reordered slices fail.
    assert!(!quads_bytes_eq_3(&cached, &h, &pre, &v));
    assert!(!quads_bytes_eq_3(&cached, &pre, &v, &h));

    // Perturbation in any of the three slices fails.
    let mut bad_pre = pre;
    bad_pre[1].taps2[3] += 0.25;
    assert!(!quads_bytes_eq_3(&cached, &bad_pre, &h, &v));

    let mut bad_h = h;
    bad_h[0].src_rect[2] += 0.25;
    assert!(!quads_bytes_eq_3(&cached, &pre, &bad_h, &v));

    let mut bad_v = v;
    bad_v[1].dst_rect[0] += 0.25;
    assert!(!quads_bytes_eq_3(&cached, &pre, &h, &bad_v));

    // Bit-level signed-zero difference is detected, matching raw byte comparison.
    let mut pos_zero = [quad(0.0)];
    let mut neg_zero = [quad(0.0)];
    pos_zero[0].dst_rect[0] = 0.0;
    neg_zero[0].dst_rect[0] = -0.0;
    let cached_pos = [pos_zero[0], h[0], v[0]];
    assert!(quads_bytes_eq_3(&cached_pos, &pos_zero, &h[..1], &v[..1]));
    assert!(!quads_bytes_eq_3(&cached_pos, &neg_zero, &h[..1], &v[..1]));
}

#[test]
fn release_targets_shrinks_blur_atlas_scratch_to_zero_bytes() {
    let mut state = BlurAtlasState::default();
    assert_eq!(state.scratch.heap_bytes(), 0);

    state.scratch.eligible.push(true);
    state.scratch.rects.push([0, 0, 32, 32]);
    state.scratch.by_depth.push(vec![(0, [0, 0, 32, 32])]);
    state.scratch.red_inputs.push(PackInput { layer_index: 0, width: 16, height: 16 });
    state.scratch.page_reused.push(false);
    state.scratch.inner_sigs.push(Some((1, 2)));
    state.scratch.tile_sigs.push(((1, 2), 3, false));
    state.scratch.tile_dirty.push(true);
    state.scratch.red_rect_by_slot.push(Some([0.0, 0.0, 16.0, 16.0]));
    state.scratch.capture_inst_scratch.push(Instance::zeroed());
    state.scratch.nested_quad_scratch.push(Instance::zeroed());
    state.scratch.capture_cmd_scratch.push(CaptureCmd::Plain {
        bind: BatchBind::Image(0),
        scissor: [0, 0, 32, 32],
        range: (0, 1),
        additive: false,
    });
    state.scratch.direct_scratch.push(quad(1.0));
    state.scratch.red_pre.push(quad(2.0));
    state.scratch.red_h.push(quad(3.0));
    state.scratch.red_v.push(quad(4.0));
    state.scratch.comp_scratch.push(Instance::zeroed());
    state.scratch.active_tiles.push(ActiveAtlasTile {
        layer_index: 0,
        rect: [0.0, 0.0, 32.0, 32.0],
        capture_rect: [0, 0, 32, 32],
        atlas_pos: [0, 0],
        size: [32, 32],
        sub_offset: [0, 0],
        sub_size: [32, 32],
        tier: BlurTier::Direct,
        source: BlurCompositeSource::DirectOut,
        composite_quad: Instance::zeroed(),
    });
    state.prev_pool_clobbered = true;
    state.layer_map.push(Some((0, 0)));

    assert!(state.scratch.heap_bytes() > 0);

    state.release_targets();
    assert_eq!(state.scratch.heap_bytes(), 0);
    assert_eq!(state.active_pages, 0);
    assert!(state.pages.is_empty());
    assert!(state.layer_map.is_empty());
    assert!(!state.prev_pool_clobbered);
}
