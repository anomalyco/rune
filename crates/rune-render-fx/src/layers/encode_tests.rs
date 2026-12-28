//! Unit tests for partial-damage inline scissor pruning (`inline_clip_scissor`) and offscreen
//! layer damage-rect filtering (`layer_encode_mask`).

#![forbid(unsafe_code)]

use super::*;
use crate::layers::cutout::InlineCutout;

fn make_layer(begin: u32, end: u32, parent: Option<usize>, clip: [f32; 4]) -> Layer {
    Layer {
        begin,
        end,
        parent,
        edges: [0.0; 4],
        vis: [0.0; 4],
        clip,
        limit: NO_CLIP,
        fade: [0; 4],
        opacity: 1.0,
        blend: Blend::SourceOver,
        blend_mode: BlendMode::Normal,
        isolated: false, filter: crate::LayerFilter::Linear, mips: false,
        blur: 0.0,
        blur_atlas: false,
        shader: None,
        mask: None,
        motion_blur: None,
        motion_blur_reach: [0.0; 2],
        scroll_fade_blur: None,
        drop_shadow: None,
        drop_shadow_reach: [0.0; 4], render_effect: None, render_effect_reach: [0.0; 4],
        fade_stops: None,
        support: 0.0,
        cache: None,
        cached_hit: false,
        planned: Planned::Inline,
        turn: None,
        free: false,
        hw_bilinear: false,
        frame: [0.0; 4],
        hole: [0.0; 4],
        inline_cutout: InlineCutout::None, dither: Default::default(),
    }
}

#[test]
fn inline_clip_scissor_prunes_disjoint_cards_and_never_returns_zero_extent() {
    let origin = [0.0, 0.0];
    let size = [1280, 720];
    let damage_bound = Some([40, 40, 80, 60]);

    // Disjoint sibling cards (left of, above, right of, below, or touching only at edge) must
    // return None without u32 underflow so `draw_layer_range` skips recursion and never issues a
    // 0x0 scissor or zero-pixel draws.
    assert_eq!(
        inline_clip_scissor([0.0, 40.0, 30.0, 100.0], origin, size, None, damage_bound),
        None,
    );
    assert_eq!(
        inline_clip_scissor([40.0, 0.0, 120.0, 30.0], origin, size, None, damage_bound),
        None,
    );
    assert_eq!(
        inline_clip_scissor([300.0, 40.0, 600.0, 200.0], origin, size, None, damage_bound),
        None,
    );
    assert_eq!(
        inline_clip_scissor([40.0, 100.0, 120.0, 240.0], origin, size, None, damage_bound),
        None,
    );
    assert_eq!(
        inline_clip_scissor([120.0, 40.0, 240.0, 100.0], origin, size, None, damage_bound),
        None,
    );

    // Overlapping card clamps to the intersection of clip and damage bound with positive extent.
    let sc = inline_clip_scissor([80.0, 20.0, 300.0, 200.0], origin, size, None, damage_bound)
        .expect("overlapping card must produce non-empty scissor");
    assert_eq!(sc, [80, 40, 40, 60]);
    assert!(sc[2] > 0 && sc[3] > 0);

    // Nested inline clips: clip intersects outer AND clip intersects bound, but the triple
    // intersection `clip ∩ outer ∩ bound` is empty -> must return None (never 0x0).
    let outer = Some([40, 40, 30, 60]); // x = 40..70
    assert_eq!(
        inline_clip_scissor([70.0, 40.0, 120.0, 100.0], origin, size, outer, damage_bound),
        None,
    );

    // Non-empty triple intersection with non-zero layer target origin.
    let sub = inline_clip_scissor(
        [150.0, 120.0, 260.0, 200.0],
        [100.0, 100.0],
        [200, 200],
        Some([20, 10, 100, 80]),
        Some([60, 25, 100, 100]),
    )
    .expect("triple intersection");
    assert_eq!(sub, [60, 25, 60, 65]);
    assert!(sub[2] > 0 && sub[3] > 0);

    // Empty, non-finite, or single-lane NaN clips/origins must always return None.
    assert_eq!(
        inline_clip_scissor([100.0, 100.0, 100.0, 200.0], origin, size, None, damage_bound),
        None,
    );
    for bad in [
        [f32::NAN, 0.0, 100.0, 100.0],
        [0.0, f32::NAN, 100.0, 100.0],
        [0.0, 0.0, f32::NAN, 100.0],
        [0.0, 0.0, 100.0, f32::NAN],
        [0.0, 0.0, f32::INFINITY, 100.0],
    ] {
        assert_eq!(inline_clip_scissor(bad, origin, size, None, damage_bound), None);
    }
    assert_eq!(
        inline_clip_scissor([40.0, 40.0, 120.0, 100.0], [f32::NAN, 0.0], size, None, damage_bound),
        None,
    );
}

#[test]
fn layer_encode_mask_skips_disjoint_render_and_scroll_fade_blur_layers() {
    // 0: Disjoint plain Render layer at [600..700, 400..500].
    // 1: Overlapping Render layer with drop shadow reaching x+30, y+30.
    // 2: ScrollFadeBlur viewport [0..800, 0..600] with top [0..800, 0..40] & bottom [0..800, 560..600] strips.
    // 3: Interior Render child inside ScrollFadeBlur overlapping damage [100..150, 200..250].
    // 4: Interior Render child inside ScrollFadeBlur disjoint from damage [600..650, 200..250].
    let l0 = make_layer(0, 2, None, NO_CLIP);
    let mut l1 = make_layer(3, 5, None, NO_CLIP);
    l1.drop_shadow = Some(0);
    l1.drop_shadow_reach = [0.0, 0.0, 30.0, 30.0];
    let mut l2 = make_layer(6, 20, None, [0.0, 0.0, 800.0, 600.0]);
    l2.scroll_fade_blur = Some(0);
    let l3 = make_layer(8, 10, Some(2), NO_CLIP);
    let l4 = make_layer(12, 14, Some(2), NO_CLIP);

    let plan = [l0, l1, l2, l3, l4];
    let dispositions = [
        Disposition::Render { rect: [600.0, 400.0, 100.0, 100.0], cache: None },
        Disposition::Render { rect: [200.0, 200.0, 50.0, 50.0], cache: None },
        Disposition::ScrollFadeBlur { rect: [0.0, 0.0, 800.0, 600.0] },
        Disposition::Render { rect: [100.0, 200.0, 50.0, 50.0], cache: None },
        Disposition::Render { rect: [600.0, 200.0, 50.0, 50.0], cache: None },
    ];
    let sfb_strips = |idx: usize| -> Option<([Option<[f32; 4]>; 4], bool)> {
        (idx == 2).then_some((
            [None, Some([0.0, 0.0, 800.0, 40.0]), None, Some([0.0, 560.0, 800.0, 600.0])],
            true,
        ))
    };

    // Damage strictly in ScrollFadeBlur's interior (hitting l3 and l1's drop-shadow halo at x=275).
    let mask_interior = layer_encode_mask(
        &plan,
        &dispositions,
        |_| true,
        sfb_strips,
        &[[110, 210, 20, 20], [270, 270, 12, 12]],
    );
    assert_eq!(mask_interior, vec![false, true, false, true, false]);

    // Damage outside l1's drop-shadow reach skips l1 as well.
    let mask_far = layer_encode_mask(
        &plan,
        &dispositions,
        |_| true,
        sfb_strips,
        &[[110, 210, 20, 20]],
    );
    assert_eq!(mask_far, vec![false, false, false, true, false]);

    // Damage hitting ScrollFadeBlur's top strip encodes l2 AND forces all children inside l2
    // (including l4, which is outside damage_rects but may be sampled by strip capture) to encode.
    let mask_strip = layer_encode_mask(
        &plan,
        &dispositions,
        |_| true,
        sfb_strips,
        &[[20, 10, 40, 20]],
    );
    assert_eq!(mask_strip, vec![false, false, true, true, true]);
}

#[test]
fn layer_encode_mask_preserves_nested_parent_child_and_cached_dependencies() {
    // 0: Parent Render [0..400, 0..400].
    // 1: Child Render [300..360, 300..360] (disjoint from [10..30, 10..30], but composited by 0!).
    // 2: Disjoint parent Render [600..800, 0..200].
    // 3: Uncached child Render [620..680, 20..80] inside disjoint parent 2 -> skips!
    // 4: Cached child Render [700..760, 20..80] inside disjoint parent 2 -> MUST encode!
    // 5: Uncached grandchild Render [710..740, 30..60] inside cached child 4 -> MUST encode!
    // 6: Inline clip [0..200, 0..200] enclosing Render child 7 [100..300, 0..200].
    let plan = [
        make_layer(0, 5, None, NO_CLIP),
        make_layer(1, 3, Some(0), NO_CLIP),
        make_layer(6, 19, None, NO_CLIP),
        make_layer(7, 9, Some(2), NO_CLIP),
        make_layer(10, 17, Some(2), NO_CLIP),
        make_layer(11, 13, Some(4), NO_CLIP),
        make_layer(20, 25, None, [0.0, 0.0, 200.0, 200.0]),
        make_layer(21, 23, Some(6), NO_CLIP),
    ];
    let dispositions = [
        Disposition::Render { rect: [0.0, 0.0, 400.0, 400.0], cache: None },
        Disposition::Render { rect: [300.0, 300.0, 60.0, 60.0], cache: None },
        Disposition::Render { rect: [600.0, 0.0, 200.0, 200.0], cache: None },
        Disposition::Render { rect: [620.0, 20.0, 60.0, 60.0], cache: None },
        Disposition::Render { rect: [700.0, 20.0, 60.0, 60.0], cache: Some((42, 99)) },
        Disposition::Render { rect: [710.0, 30.0, 30.0, 30.0], cache: None },
        Disposition::Inline,
        Disposition::Render { rect: [100.0, 0.0, 200.0, 200.0], cache: None },
    ];

    // Damage at [10..30, 10..30] hits parent 0 (forcing child 1 to encode), misses parent 2
    // (skipping uncached child 3, while cached child 4 & grandchild 5 still encode), and
    // damage at [250..280, 50..80] falls outside inline clip 6 so child 7 skips!
    let mask = layer_encode_mask(
        &plan,
        &dispositions,
        |_| true,
        |_| None,
        &[[10, 10, 20, 20], [250, 50, 30, 30]],
    );
    assert_eq!(mask, vec![true, true, false, false, true, true, false, false]);

    // When parent 0 already has `skip_render == true` (`target_will_encode(0) == false`),
    // child 1 is not composited this frame and skips encoding too.
    let mask_parent_skipped = layer_encode_mask(
        &plan,
        &dispositions,
        |idx| idx != 0,
        |_| None,
        &[[10, 10, 20, 20]],
    );
    assert_eq!(
        mask_parent_skipped,
        vec![true, false, false, false, true, true, false, false],
    );
}
