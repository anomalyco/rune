//! Unit tests for localized partial-damage admission of unchanged-overlapped and covered-changed
//! spatial layers while keeping `ScrollFadeBlur` and `BackdropBlur` fail-closed.

use bytemuck::Zeroable;

use super::{
    BlurHazard, BlurPrefix, FrameRenderMode, LayerContentSig, LayerHazard, LayerHazards,
    LayerPartialMode, RetainedHazards, check_hazards_for_rects, f32_bits, f32x4_bits,
};
use crate::{INSTANCE_WORDS, Instance, KIND_BACKDROP_BLUR, NO_CLIP};

fn mode_ok() -> FrameRenderMode {
    FrameRenderMode {
        viewport_matches: true,
        dst_copy_src: true,
        srgb_blend: true,
        fade_stops: [0; 2],
        allow_layer_redraw: true,
    }
}

fn spatial_layer(
    local_bounds: [i32; 4],
    screen_bounds: [i32; 4],
    blur: f32,
    turn: Option<(f32, [f32; 2])>,
    content: LayerContentSig,
) -> LayerHazard {
    LayerHazard {
        local_bounds,
        screen_bounds,
        rect_bits: f32x4_bits([
            local_bounds[0] as f32,
            local_bounds[1] as f32,
            (local_bounds[2] - local_bounds[0]) as f32,
            (local_bounds[3] - local_bounds[1]) as f32,
        ]),
        clip_bits: f32x4_bits(NO_CLIP),
        enclosing: None,
        opacity_bits: f32_bits(1.0),
        blur_bits: f32_bits(blur),
        blend: 0,
        turn_bits: turn.map(|(a, p)| [1, f32_bits(a), f32_bits(p[0]), f32_bits(p[1]), 0, 0, 0, 0, 0, 0]),
        free: turn.is_some(),
        fade: [0; 4],
        hole_bits: [0; 4],
        effect_sig: (0, 0),
        partial_mode: LayerPartialMode::DisjointOnly,
        content,
    }
}

fn sfb_layer(bounds: [i32; 4], effect_sig: (u64, u64), content: LayerContentSig) -> LayerHazard {
    LayerHazard {
        local_bounds: bounds,
        screen_bounds: bounds,
        rect_bits: f32x4_bits([
            bounds[0] as f32,
            bounds[1] as f32,
            (bounds[2] - bounds[0]) as f32,
            (bounds[3] - bounds[1]) as f32,
        ]),
        clip_bits: f32x4_bits(NO_CLIP),
        enclosing: None,
        opacity_bits: f32_bits(1.0),
        blur_bits: 0,
        blend: 0,
        turn_bits: None,
        free: false,
        fade: [0; 4],
        hole_bits: [0; 4],
        effect_sig,
        partial_mode: LayerPartialMode::DisjointOnly,
        content,
    }
}

fn backdrop_blur_hazard(bounds: [i32; 4]) -> BlurHazard {
    let inst = Instance {
        rect: [bounds[0] as f32, bounds[1] as f32, (bounds[2] - bounds[0]) as f32, (bounds[3] - bounds[1]) as f32],
        fill: [0.0, 0.0, 0.0, 1.0],
        clip: NO_CLIP,
        params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        ..Instance::zeroed()
    };
    let mut instance_words = [0u32; INSTANCE_WORDS];
    instance_words.copy_from_slice(bytemuck::cast_slice(std::slice::from_ref(&inst)));
    BlurHazard {
        at: 0,
        rect_bounds: bounds,
        bounds,
        instance_words,
        region_bits: f32x4_bits([bounds[0] as f32, bounds[1] as f32, bounds[2] as f32, bounds[3] as f32]),
        has_fade: false,
        prepared: true,
        is_root: true,
        enclosing: None,
        cache_eligible: false,
        pyramid_cached: false,
    }
}

#[test]
fn spatial_render_and_cached_layers_allow_unchanged_overlap_and_covered_changes() {
    let c1 = LayerContentSig::Rendered { len: 3, hash: (1, 2) };
    let c2 = LayerContentSig::Rendered { len: 3, hash: (9, 8) };
    let turned = spatial_layer(
        [19, 59, 51, 91],
        [189, 69, 221, 101],
        0.0,
        Some((std::f32::consts::PI, [120.0, 80.0])),
        c1,
    );
    let turned_edited = spatial_layer(
        [19, 59, 51, 91],
        [189, 69, 221, 101],
        0.0,
        Some((std::f32::consts::PI, [120.0, 80.0])),
        c2,
    );
    let turned_rotated = spatial_layer(
        [19, 59, 51, 91],
        [170, 50, 230, 110],
        0.0,
        Some((std::f32::consts::PI + 0.25, [120.0, 80.0])),
        c1,
    );
    let haz = |entries: Vec<LayerHazard>| LayerHazards { entries, ..Default::default() };
    let prev = RetainedHazards { layers: vec![turned.clone()], srgb_blend: true, ..Default::default() };
    let empty_prev = RetainedHazards { srgb_blend: true, ..Default::default() };

    let overlap_screen = [[195, 75, 210, 90]];
    let overlap_local = [[25, 65, 40, 80]];
    let cover_both = [[19, 59, 51, 91], [189, 69, 221, 101]];
    let cover_only_screen = [[189, 69, 221, 101]];
    let cover_old_and_new = [[19, 59, 51, 91], [170, 50, 230, 110]];

    // Unchanged turned layer: overlapped on either local or screen bounds is admitted.
    assert_eq!(check_hazards_for_rects(Some(&prev), &[], &haz(vec![turned.clone()]), &overlap_screen, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev), &[], &haz(vec![turned.clone()]), &overlap_local, mode_ok(), BlurPrefix::NONE), Ok(()));

    // Changed / added / removed turned layer requires covering BOTH local_bounds and screen_bounds.
    assert_eq!(check_hazards_for_rects(Some(&prev), &[], &haz(vec![turned_edited.clone()]), &overlap_screen, mode_ok(), BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(Some(&prev), &[], &haz(vec![turned_edited.clone()]), &cover_only_screen, mode_ok(), BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(Some(&prev), &[], &haz(vec![turned_edited]), &cover_both, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev), &[], &haz(vec![turned_rotated.clone()]), &cover_both, mode_ok(), BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(Some(&prev), &[], &haz(vec![turned_rotated]), &cover_old_and_new, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&empty_prev), &[], &haz(vec![turned.clone()]), &cover_both, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev), &[], &haz(vec![]), &cover_both, mode_ok(), BlurPrefix::NONE), Ok(()));

    // Cached blurred layer follows the same covered-change and unchanged-overlap rules.
    let cached_a = spatial_layer(
        [20, 20, 100, 100],
        [20, 20, 100, 100],
        6.0,
        None,
        LayerContentSig::Cached { target_identity: 1, cache: Some((1, 2)), content_size: [80, 80] },
    );
    let cached_b = spatial_layer(
        [20, 20, 100, 100],
        [20, 20, 100, 100],
        6.0,
        None,
        LayerContentSig::Cached { target_identity: 2, cache: Some((1, 3)), content_size: [80, 80] },
    );
    let prev_cached = RetainedHazards { layers: vec![cached_a.clone()], srgb_blend: true, ..Default::default() };
    assert_eq!(check_hazards_for_rects(Some(&prev_cached), &[], &haz(vec![cached_a]), &[[30, 30, 50, 50]], mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev_cached), &[], &haz(vec![cached_b.clone()]), &[[30, 30, 50, 50]], mode_ok(), BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(Some(&prev_cached), &[], &haz(vec![cached_b]), &[[20, 20, 100, 100]], mode_ok(), BlurPrefix::NONE), Ok(()));

    // ScrollBlit (`allow_layer_redraw = false`) forces spatial layers back to strict DisjointOnly.
    let scroll_mode = FrameRenderMode { allow_layer_redraw: false, ..mode_ok() };
    assert_eq!(check_hazards_for_rects(Some(&prev), &[], &haz(vec![turned.clone()]), &overlap_screen, scroll_mode, BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(Some(&prev), &[], &haz(vec![turned]), &[[100, 120, 130, 140]], scroll_mode, BlurPrefix::NONE), Ok(()));
}

#[test]
fn scroll_fade_blur_and_backdrop_blur_stay_strictly_disjoint_only() {
    let c1 = LayerContentSig::Rendered { len: 4, hash: (11, 22) };
    let c2 = LayerContentSig::Rendered { len: 4, hash: (33, 44) };
    let sfb = sfb_layer([20, 20, 120, 100], (0x1234, 0x5678), c1);
    let sfb_changed = sfb_layer([20, 20, 120, 100], (0x1234, 0x5678), c2);
    let haz = |entries: Vec<LayerHazard>| LayerHazards { entries, ..Default::default() };
    let prev_sfb = RetainedHazards { layers: vec![sfb.clone()], srgb_blend: true, ..Default::default() };

    let disjoint = [[200, 20, 240, 60]];
    let overlap = [[40, 40, 60, 60]];
    let full_cover = [[0, 0, 200, 200]];

    // ScrollFadeBlur: disjoint unchanged is OK, overlapped or covered-changed MUST still fail closed.
    assert_eq!(check_hazards_for_rects(Some(&prev_sfb), &[], &haz(vec![sfb.clone()]), &disjoint, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev_sfb), &[], &haz(vec![sfb.clone()]), &overlap, mode_ok(), BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(Some(&prev_sfb), &[], &haz(vec![sfb]), &full_cover, mode_ok(), BlurPrefix::NONE), Err("layer"));
    assert_eq!(check_hazards_for_rects(Some(&prev_sfb), &[], &haz(vec![sfb_changed]), &full_cover, mode_ok(), BlurPrefix::NONE), Err("layer"));

    // BackdropBlur: overlapped or covered MUST still fail closed.
    let blur = backdrop_blur_hazard([20, 20, 100, 80]);
    let prev_blur = RetainedHazards { blurs: vec![blur.clone()], srgb_blend: true, ..Default::default() };
    assert_eq!(check_hazards_for_rects(Some(&prev_blur), &[blur.clone()], &LayerHazards::default(), &disjoint, mode_ok(), BlurPrefix::NONE), Ok(()));
    assert_eq!(check_hazards_for_rects(Some(&prev_blur), &[blur.clone()], &LayerHazards::default(), &overlap, mode_ok(), BlurPrefix::NONE), Err("backdrop blur"));
    assert_eq!(check_hazards_for_rects(Some(&prev_blur), &[blur], &LayerHazards::default(), &full_cover, mode_ok(), BlurPrefix::NONE), Err("backdrop blur"));
}
