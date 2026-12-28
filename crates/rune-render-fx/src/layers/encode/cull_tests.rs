//! Unit tests for inline/spilled `layer_encode_mask` plans and clean-frame offscreen pre-checks.

use super::*;
use crate::layers::cutout::InlineCutout;

fn make_layer(begin: u32, end: u32, parent: Option<usize>) -> Layer {
    Layer {
        begin,
        end,
        parent,
        edges: [0.0; 4],
        vis: [0.0; 4],
        clip: NO_CLIP,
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
fn layer_encode_mask_inline_and_spilled_plans_match_expected() {
    for (count, expect_spilled) in [(64usize, false), (80usize, true)] {
        let mut plan = Vec::with_capacity(count);
        let mut dispositions = Vec::with_capacity(count);
        // Index 0: overlapping parent; index 1: disjoint child forced on by parent 0.
        plan.push(make_layer(0, 3, None));
        dispositions.push(Disposition::Render { rect: [0.0, 0.0, 40.0, 40.0], cache: None });
        plan.push(make_layer(1, 2, Some(0)));
        dispositions
            .push(Disposition::Render { rect: [900.0, 900.0, 20.0, 20.0], cache: None });
        for i in 2..count {
            let b = (i * 4) as u32;
            plan.push(make_layer(b, b + 1, None));
            let disp = if i + 1 == count {
                Disposition::Render { rect: [10.0, 10.0, 20.0, 20.0], cache: None }
            } else {
                Disposition::Render { rect: [500.0, 500.0, 20.0, 20.0], cache: None }
            };
            dispositions.push(disp);
        }
        let mask = layer_encode_mask(&plan, &dispositions, |_| true, |_| None, &[[5, 5, 10, 10]]);
        assert_eq!(mask.len(), count);
        assert_eq!(mask.spilled(), expect_spilled);
        assert!(mask[0] && mask[1] && mask[count - 1]);
        assert!(mask[2..count - 1].iter().all(|&m| !m));
    }
}

#[test]
fn has_dirty_offscreen_work_covers_inline_spilled_cached_and_blur_atlas() {
    let r = [0.0, 0.0, 10.0, 10.0];
    let cycle = [
        Disposition::Skip,
        Disposition::Inline,
        Disposition::InlineCutout(0),
        Disposition::Cached { rect: r, cache: Some((1, 2)) },
        Disposition::BlurAtlas { rect: r },
        Disposition::Render { rect: r, cache: None },
        Disposition::Tiled { rect: r },
        Disposition::ScrollFadeBlur { rect: r },
    ];
    assert!(!has_dirty_offscreen_work(&[], |_| true, |_| true, |_| true, false));
    assert!(has_dirty_offscreen_work(&[], |_| false, |_| false, |_| false, true));

    for count in [64usize, 80usize] {
        let disps: Vec<_> = cycle.iter().copied().cycle().take(count).collect();
        assert!(!has_dirty_offscreen_work(&disps, |_| false, |_| false, |_| false, false));
        // Dirty predicates on non-encoded variants (Skip/Inline/InlineCutout/Cached/BlurAtlas) stay false.
        let is_non_encoded = |i: usize| i % cycle.len() < 5;
        assert!(!has_dirty_offscreen_work(
            &disps,
            is_non_encoded,
            is_non_encoded,
            is_non_encoded,
            false,
        ));
        let base = count - cycle.len();
        assert!(has_dirty_offscreen_work(&disps, |i| i == base + 5, |_| false, |_| false, false));
        assert!(has_dirty_offscreen_work(&disps, |_| false, |i| i == base + 6, |_| false, false));
        assert!(has_dirty_offscreen_work(&disps, |_| false, |_| false, |i| i == base + 7, false));
    }

    // Empty page never encodes; cached page with skipped blur stays clean.
    assert!(!blur_atlas_page_needs_encode(false, false, PageCaptureMode::Full, false, 4, 2));
    assert!(!blur_atlas_page_needs_encode(true, false, PageCaptureMode::Skip, true, 4, 2));
    assert!(!blur_atlas_page_needs_encode(true, false, PageCaptureMode::Skip, false, 0, 0));
    // Dirty capture or Direct/Reduced blur triggers encoding.
    assert!(blur_atlas_page_needs_encode(true, false, PageCaptureMode::Incremental, true, 0, 0));
    assert!(blur_atlas_page_needs_encode(true, false, PageCaptureMode::Skip, false, 1, 0));
    assert!(blur_atlas_page_needs_encode(true, false, PageCaptureMode::Skip, false, 0, 1));
    // Delayed-only cohort clear (`tiles.is_empty() && !cohort_layout.is_empty()`) stays dirty.
    let delayed_clear =
        blur_atlas_page_needs_encode(false, true, PageCaptureMode::Full, true, 0, 0);
    assert!(delayed_clear);
    assert!(has_dirty_offscreen_work(&[], |_| false, |_| false, |_| false, delayed_clear));
    assert!(!blur_atlas_page_needs_encode(false, true, PageCaptureMode::Skip, true, 0, 0));
}
