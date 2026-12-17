use super::{Damage, GlyphAtlas, Plan};

#[test]
fn unchanged_diff_marks_the_placeholder_before_it_becomes_a_present_rect() {
    let mut damage = Damage::default();
    let mut draw = |previous| {
        damage.plan_with(
            previous,
            &[],
            (640, 480),
            [0., 0., 0., 1.],
            1,
            GlyphAtlas::default(),
            [0.; 2],
            true,
            false,
        )
    };
    assert!(matches!(draw(None), Plan::All(_)));
    assert_eq!(
        draw(Some(&[])),
        Plan::Part {
            draw: vec![[0, 0, 1, 1]],
            present: vec![[0, 0, 1, 1]]
        }
    );
    assert!(damage.synthetic_present);
    let whole = damage.plan_with(
        None,
        &[],
        (0, 0),
        [0.; 4],
        1,
        GlyphAtlas::default(),
        [0.; 2],
        true,
        false,
    );
    assert!(matches!(whole, Plan::All("empty")));
    assert!(!damage.synthetic_present);
    damage.synthetic_present = true;
    damage.reset();
    assert!(!damage.synthetic_present);
}

#[test]
fn surface_rects_keep_stationary_frames_quiet_and_localize_advancing_surfaces() {
    use crate::render::{Instance, KIND_RECT, NO_CLIP};

    let mut damage = Damage::default();
    let size = (1000u32, 800u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let rect = |x: f32, y: f32, w: f32, h: f32, fill: f32| Instance {
        rect: [x, y, w, h],
        radii: [0.0; 4],
        fill: [fill, fill, fill, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    let base = [rect(10.0, 10.0, 20.0, 20.0, 0.5)];
    let edited = [rect(10.0, 10.0, 20.0, 20.0, 0.9)];

    // Frame 0: initial swapchain baseline draws whole.
    let p0 = damage
        .plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            None,
            &base,
            size,
            clear,
            1,
            GlyphAtlas::default(),
            [0.0; 2],
            true,
            false,
            &[],
            &[[400, 100, 900, 500]],
            0,
            true,
        )
        .plan
        .into_plan();
    assert!(matches!(p0, Plan::All("no previous frame")));

    // Frame 1: stationary NativeSurface (&[]) + unchanged UI -> 0 dirty rects (1x1 synthetic present).
    let p1 = damage
        .plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            Some(&base),
            &base,
            size,
            clear,
            1,
            GlyphAtlas::default(),
            [0.0; 2],
            true,
            false,
            &[],
            &[],
            0,
            true,
        )
        .plan
        .into_plan();
    assert_eq!(
        p1,
        Plan::Part {
            draw: vec![[0, 0, 1, 1]],
            present: vec![[0, 0, 1, 1]],
        }
    );
    assert!(damage.synthetic_present);

    // Frame 2: advancing NativeSurface sub-rect ([420, 140, 460, 180]) + unchanged UI -> tight partial!
    let p2 = damage
        .plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            Some(&base),
            &base,
            size,
            clear,
            1,
            GlyphAtlas::default(),
            [0.0; 2],
            true,
            false,
            &[],
            &[[420, 140, 460, 180]],
            0,
            true,
        )
        .plan
        .into_plan();
    assert_eq!(
        p2,
        Plan::Part {
            draw: vec![[420, 140, 40, 40]],
            present: vec![[420, 140, 460, 180]],
        }
    );
    assert!(!damage.synthetic_present);

    // Frame 3: simultaneous UI edit ([10, 10, 20, 20]) + advancing surface sub-rect merges cleanly into 2 rects.
    let p3 = damage
        .plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            Some(&base),
            &edited,
            size,
            clear,
            1,
            GlyphAtlas::default(),
            [0.0; 2],
            true,
            false,
            &[],
            &[[420, 140, 460, 180]],
            0,
            true,
        )
        .plan
        .into_plan();
    let Plan::Part { draw, present } = p3 else {
        panic!("expected merged partial plan, got {p3:?}");
    };
    assert_eq!(draw.len(), 2);
    assert_eq!(present.len(), 2);
    assert!(present.contains(&[420, 140, 460, 180]));

    // Frame 4: full-screen advancing NativeSurface (> 60% of 1000x800) falls back to Plan::All.
    let p4 = damage
        .plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            Some(&edited),
            &edited,
            size,
            clear,
            1,
            GlyphAtlas::default(),
            [0.0; 2],
            true,
            false,
            &[],
            &[[0, 0, 950, 750]],
            0,
            true,
        )
        .plan
        .into_plan();
    assert_eq!(p4, Plan::All("most of it changed"));
}

#[test]
fn note_whole_updates_shape_and_atlas_baseline_without_diffing() {
    let size = (1000, 800);
    let clear = [0.06, 0.07, 0.09, 1.0];
    let atlas = GlyphAtlas { resets: 2, rasterized: 17, dirty_rows: false, pending_fills: false };
    let mut damage = Damage::default();
    assert!(!damage.current(size, clear, 3));

    damage.note_whole(size, clear, 3, atlas, [0.25, 0.75]);
    assert!(damage.current(size, clear, 3));
    assert!(!damage.synthetic_present);
    assert_eq!(damage.seen, None);
    assert!(damage.scratch.counts_is_empty());
}

#[test]
fn scroll_hint_32_row_periodic_colors_prefers_true_minus_72_over_aliased_plus_48() {
    use bytemuck::Zeroable;
    use crate::render::{Instance, KIND_GLYPH, KIND_RECT, NO_CLIP};

    let size = (1280u32, 816u32);
    let clear = [0.06, 0.07, 0.09, 1.0];
    let atlas = GlyphAtlas::default();
    let vp_clip = [0.0, 48.0, 1280.0, 816.0];

    // 32 visible rows × 5 instances/row (= 160 middle instances) with 5 repeating background
    // shades scrolling by 3 rows (-72 px): uniform 32-probe stride (160 / 32 = 5) previously
    // aliased 100% onto background rects and selected bogus +48 px (30 hits) over true -72 px (29).
    let build = |scroll_rows: usize| -> Vec<Instance> {
        let mut out = Vec::with_capacity(2 + 32 * 5);
        out.push(Instance {
            rect: [0.0, 0.0, 1280.0, 48.0],
            fill: [0.1, 0.1, 0.12, 1.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        });
        out.push(Instance {
            rect: [0.0, 48.0, 1280.0, 768.0],
            fill: clear,
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        });
        for i in 0..32usize {
            let row = i + scroll_rows;
            let y = 48.0 + i as f32 * 24.0;
            let shade = 0.12 + (row % 5) as f32 * 0.02;
            out.push(Instance {
                rect: [16.0, y + 2.0, 1248.0, 20.0],
                radii: [4.0; 4],
                fill: [shade, 0.14, 0.18, 1.0],
                params: [0.0, KIND_RECT, 0.0, 1.0],
                clip: vp_clip,
                ..Zeroable::zeroed()
            });
            for col in 0..4usize {
                out.push(Instance {
                    rect: [32.0 + col as f32 * 160.0, y + 5.0, 8.0, 14.0],
                    fill: [(row * 10 + col) as f32, 0.85, 0.9, 1.0],
                    params: [0.0, KIND_GLYPH, 0.0, 1.0],
                    clip: vp_clip,
                    ..Zeroable::zeroed()
                });
            }
        }
        out
    };

    let f0 = build(0);
    let f1 = build(3);
    assert_eq!(
        super::scroll::detect_fast_scroll_delta(&f0, &f1, 2, 0, size),
        Some((0, -72)),
        "32-row periodic-color scroll must detect true -72 px delta instead of aliased +48 px",
    );

    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &f0, size, clear, 1, atlas, [0.0; 2], true, false);
    let Plan::ScrollBlit { blit, .. } =
        dmg.plan_with(Some(&f0), &f1, size, clear, 1, atlas, [0.0; 2], true, false)
    else {
        panic!("expected Plan::ScrollBlit for 32-row -72 px scroll");
    };
    assert_eq!(blit.delta(), (0, -72));
}

#[test]
fn hinted_scroll_blit_does_not_override_cheaper_suffix_occluded_partial_damage() {
    use bytemuck::Zeroable;
    use crate::render::{Instance, KIND_GLYPH, KIND_IMAGE, KIND_RECT, NO_CLIP};
    use super::InlinePlan;

    let size = (1220u32, 2712u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let atlas = GlyphAtlas::default();
    let sheet = Instance {
        rect: [0.0, 760.0, 1220.0, 1952.0],
        radii: [28.8, 28.8, 0.0, 0.0],
        fill: [0.12, 0.13, 0.16, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    };
    let build = |grid_dy: f32| -> Vec<Instance> {
        let mut out = Vec::with_capacity(64 + 2 + 320);
        // 64 shifted background tiles (>= 64 hinted-scroll threshold) behind a static opaque sheet.
        for i in 0..64usize {
            let col = (i % 4) as f32;
            let row = (i / 4) as f32;
            let x = 16.0 + col * 300.0;
            let y = (row * 170.0 + grid_dy).rem_euclid(2712.0);
            out.push(Instance {
                rect: [x, y, 288.0, 160.0],
                fill: [0.0, 0.0, 0.0, 1.0],
                params: [0.0, KIND_IMAGE, 1.0, 1.0],
                uv: [i as f32, 0.0, 64.0, 64.0],
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            });
        }
        out.push(Instance {
            rect: [0.0, 0.0, 1220.0, 2712.0],
            fill: [0.0, 0.0, 0.0, 0.45],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        });
        out.push(sheet);
        for g in 0..320usize {
            out.push(Instance {
                rect: [48.0 + (g % 32) as f32 * 24.0, 824.0 + (g / 32) as f32 * 28.0, 8.0, 12.0],
                fill: [g as f32, 0.9, 0.9, 1.0],
                params: [0.0, KIND_GLYPH, 0.0, 1.0],
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            });
        }
        out
    };

    let f0 = build(0.0);
    let f1 = build(48.0);
    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        None, &f0, size, clear, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true,
    );
    let planned = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&f0), &f1, size, clear, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true,
    );
    let InlinePlan::Part { present, .. } = planned.plan else {
        panic!("hinted ScrollBlit must not override cheaper suffix-occluded partial damage, got {:?}", planned.plan);
    };
    let interior = [48i32, 824, 1172, 2680];
    assert!(
        present.iter().all(|r| r[2] <= interior[0] || interior[2] <= r[0] || r[3] <= interior[1] || interior[3] <= r[1]),
        "partial damage must exclude static sheet interior: {present:?}",
    );
}

#[test]
fn scroll_hint_continuity_and_coalesced_dirty_image_pages_preserve_scroll_blit() {
    use bytemuck::Zeroable;
    use crate::pixels::DirtyAtlasRect;
    use crate::render::{Instance, KIND_IMAGE, KIND_RECT, NO_CLIP};
    use super::InlinePlan;

    let size = (1080u32, 1920u32);
    let clear = [0.04, 0.05, 0.07, 1.0];
    let atlas = GlyphAtlas::default();
    let vp_clip = [0.0, 0.0, 1080.0, 1920.0];

    // 4 cols × 10 rows = 40 cards × 2 instances/card (background + image) = 80 shifted instances
    // (`64 <= 80 <= MANY = 1024`), so pre-diff fast accept depends directly on `scrolling_hint`
    // continuity when `st.scrolling()` clears mid-glide.
    let build = |scroll_y: f32| -> Vec<Instance> {
        let mut out = Vec::with_capacity(1 + 40 * 2);
        out.push(Instance {
            rect: [0.0, 0.0, 1080.0, 1920.0],
            fill: clear,
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        });
        for row in 0..10usize {
            let y = row as f32 * 220.0 - scroll_y;
            for col in 0..4usize {
                let x = 20.0 + col as f32 * 260.0;
                let idx = row * 4 + col;
                let page = (idx / 4) as f32; // 10 distinct pages (pages 0..10)
                let slot_col = (idx % 4) as f32;
                out.push(Instance {
                    rect: [x, y, 240.0, 200.0],
                    radii: [8.0; 4],
                    fill: [0.12 + (idx % 7) as f32 * 0.01, 0.14, 0.18, 1.0],
                    params: [0.0, KIND_RECT, 0.0, 1.0],
                    clip: vp_clip,
                    ..Zeroable::zeroed()
                });
                out.push(Instance {
                    rect: [x + 8.0, y + 8.0, 224.0, 140.0],
                    fill: [0.0, 0.0, 0.0, 1.0],
                    params: [page, KIND_IMAGE, 1.0, 1.0],
                    uv: [slot_col * 128.0, 0.0, 128.0, 128.0],
                    clip: vp_clip,
                    ..Zeroable::zeroed()
                });
            }
        }
        out
    };

    let f0 = build(0.0);
    let f1 = build(48.0);
    let f2 = build(96.0);

    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        None, &f0, size, clear, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true,
    );

    // Frame 1: hinted scroll (`scrolling_hint = true`) establishes ScrollBlit continuity.
    let p1 = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&f0), &f1, size, clear, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true,
    );
    let InlinePlan::ScrollBlit { blit: b1, .. } = p1.plan else {
        panic!("expected ScrollBlit on hinted scroll frame, got {:?}", p1.plan);
    };
    assert_eq!(b1.delta(), (0, -48));

    // Frame 2: coasting tick where `scrolling_hint` transiently cleared (`false`) AND newly landed
    // thumbnails emit redundant/subsumed dirty rects on page 2 plus an unrelated offscreen page 99.
    // Must stay on `ScrollBlit`, repainting ONLY the affected page-2 cards without running
    // `classify_changed_from_inline` or aborting `ScrollBlit` across unaffected pages.
    let dirty_landing = [
        DirtyAtlasRect { page: 2, rect: [0, 0, 128, 128], slot: [0, 0, 128, 128] },
        DirtyAtlasRect { page: 2, rect: [0, 0, 128, 128], slot: [0, 0, 128, 128] },
        DirtyAtlasRect { page: 2, rect: [0, 0, 512, 512], slot: [0, 0, 512, 512] },
        DirtyAtlasRect { page: 99, rect: [0, 0, 512, 512], slot: [0, 0, 512, 512] },
    ];
    let p2 = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&f1), &f2, size, clear, 1, atlas, [0.0; 2], true, &dirty_landing, &[], 0, true, false,
    );
    let InlinePlan::ScrollBlit { blit: b2, draw, .. } = p2.plan else {
        panic!(
            "coasting scroll tick with localized dirty image page must stay on ScrollBlit, got {:?}",
            p2.plan
        );
    };
    assert_eq!(b2.delta(), (0, -48));
    assert!(
        p2.first_dirty_image.is_some(),
        "visible page-2 landing must report first_dirty_image"
    );
    // Page 2 holds row 2 (`y = 440 - 96 = 344`, image `y = 352..492`): dirty draw strips must
    // cover row 2's image band while leaving unaffected mid-viewport rows (e.g. row 5 `y = 1004..1160`)
    // untouched so GPU ScrollBlit copies them without redrawing.
    let row2_covered = draw
        .iter()
        .any(|&[x, y, w, h]| x <= 28 && x + w >= 252 && y <= 352 && y + h >= 492);
    assert!(row2_covered, "page-2 dirty thumbnail must be covered in draw={draw:?}");
    let row5_touched = draw
        .iter()
        .any(|&[_, y, _, h]| y < 1152 && y + h > 1012);
    assert!(!row5_touched, "unaffected page-5 cards must stay out of dirty draw={draw:?}");
    // Pre-diff fast acceptance bypassed `classify_changed_from_inline` completely.
    assert!(
        dmg.scratch.counts_is_empty(),
        "scroll-hint continuity must fast-accept ScrollBlit without running multiset diff"
    );

    // Frame 3: visible high-page (`page = 72 >= 64`) thumbnail landing exercises `DirtyPageMask::has_high`
    // while preserving `ScrollBlit` across unaffected pages.
    let mut f3 = build(144.0);
    // Retarget row 3 col 0's image instance (`idx = 1 + (3 * 4) * 2 + 1 = 26`) to atlas page 72.
    let high_page_img_idx = 1 + (3 * 4) * 2 + 1;
    f3[high_page_img_idx].params[0] = 72.0;
    let mut f2_high = f2.clone();
    f2_high[high_page_img_idx].params[0] = 72.0;
    let high_dirty = [
        DirtyAtlasRect { page: 72, rect: [0, 0, 128, 128], slot: [0, 0, 128, 128] },
        DirtyAtlasRect { page: 120, rect: [0, 0, 512, 512], slot: [0, 0, 512, 512] },
    ];
    let p3 = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&f2_high), &f3, size, clear, 1, atlas, [0.0; 2], true, &high_dirty, &[], 0, true, false,
    );
    let InlinePlan::ScrollBlit { blit: b3, draw: draw3, .. } = p3.plan else {
        panic!("visible high-page (>= 64) dirty image must preserve ScrollBlit, got {:?}", p3.plan);
    };
    assert_eq!(b3.delta(), (0, -48));
    assert_eq!(p3.first_dirty_image, Some(high_page_img_idx));
    // Row 3 col 0 at `scroll_y = 144.0`: `y = 660 - 144 = 516`, image `x = 28..252`, `y = 524..664`.
    let high_covered = draw3
        .iter()
        .any(|&[x, y, w, h]| x <= 28 && x + w >= 252 && y <= 524 && y + h >= 664);
    assert!(high_covered, "page-72 dirty thumbnail must be covered in draw={draw3:?}");
    assert!(
        dmg.scroll_continuity.peek(1, size).is_some(),
        "active ScrollBlit must keep Damage-owned scroll_continuity live"
    );

    // Settled stationary frame (`f3 -> f3`, `scrolling_hint = false`) clears continuity immediately.
    let p_still = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&f3), &f3, size, clear, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false,
    );
    assert!(matches!(p_still.plan, InlinePlan::Part { .. }));
    assert_eq!(
        dmg.scroll_continuity.peek(1, size),
        None,
        "settled stationary frame without scrolling_hint must clear scroll_continuity immediately"
    );

    // Re-arm continuity with a scroll, then verify whole-frame invalidation (`in_place = false`,
    // matching `DirtyImages::Whole` or a full tab/content switch) clears continuity immediately.
    let _ = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&f0), &f1, size, clear, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true,
    );
    assert!(dmg.scroll_continuity.peek(1, size).is_some());
    let p_whole = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&f1), &f2, size, clear, 1, atlas, [0.0; 2], false, &[], &[], 0, true, true,
    );
    assert!(matches!(p_whole.plan, InlinePlan::All(_)));
    assert_eq!(
        dmg.scroll_continuity.peek(1, size),
        None,
        "whole-frame invalidation / content switch must clear scroll_continuity immediately"
    );

    // Re-arm and verify `note_whole` and `reset()` both clear Damage-owned scroll continuity.
    let _ = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&f0), &f1, size, clear, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true,
    );
    assert!(dmg.scroll_continuity.peek(1, size).is_some());
    dmg.note_whole(size, clear, 1, atlas, [0.0; 2]);
    assert_eq!(dmg.scroll_continuity.peek(1, size), None);
    let _ = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&f0), &f1, size, clear, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true,
    );
    assert!(dmg.scroll_continuity.peek(1, size).is_some());
    dmg.reset();
    assert_eq!(dmg.scroll_continuity.peek(1, size), None);
}

#[test]
fn dirty_image_inside_pointwise_mask_and_fade_layers_stays_partial_and_rejects_cache_or_blur() {
    use bytemuck::Zeroable;
    use crate::pixels::DirtyAtlasRect;
    use crate::render::{
        Instance, KIND_IMAGE, KIND_RECT, LAYER_DROP_SHADOW_PARAM, LAYER_FADE_STOPS_PARAM,
        LAYER_MASK_PARAM, LAYER_MOTION_BLUR_PARAM, LAYER_SHADER_PARAM, LayerSpec, NO_CLIP,
    };
    use super::InlinePlan;

    let size = (1280u32, 800u32);
    let clear = [0.05, 0.06, 0.08, 1.0];
    let atlas = GlyphAtlas::default();
    let layer_clip = [100.0, 120.0, 300.0, 260.0];
    let dirty = [DirtyAtlasRect { page: 0, rect: [0, 0, 128, 128], slot: [0, 0, 128, 128] }];

    let build = |layer: Instance| -> Vec<Instance> {
        vec![
            Instance {
                rect: [0.0, 0.0, 1280.0, 800.0],
                fill: clear,
                params: [0.0, KIND_RECT, 0.0, 1.0],
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            },
            layer,
            // Image intentionally extends outside `layer_clip` (`x = 80..360, y = 100..300`) so we
            // assert that localized damage is clipped to the enclosing layer clip (`[99, 119, 301, 261]`).
            Instance {
                rect: [80.0, 100.0, 280.0, 200.0],
                fill: [0.0, 0.0, 0.0, 1.0],
                params: [0.0, KIND_IMAGE, 1.0, 1.0],
                uv: [0.0, 0.0, 128.0, 128.0],
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            },
            Instance::end_layer(),
        ]
    };

    // 1. Pointwise non-cached `LAYER_MASK_PARAM` (rounded/linear mask) and `LAYER_FADE_STOPS_PARAM`
    //    (scroll-edge fade) layers localize `DirtyAtlasRect` to `InlinePlan::Part` clipped to the
    //    enclosing layer clip, and leave the following unchanged frame on `InlinePlan::Part` (no
    //    whole-frame `"image"` -> `"kept behind"` cascade).
    for (label, param3) in [
        ("LAYER_MASK_PARAM", LAYER_MASK_PARAM),
        ("LAYER_FADE_STOPS_PARAM", LAYER_FADE_STOPS_PARAM),
    ] {
        let mut layer = Instance::begin_layer(
            [80.0, 100.0, 280.0, 200.0],
            layer_clip,
            LayerSpec { clip_radius: 12.0, ..LayerSpec::default() },
        );
        layer.params[3] = param3;
        let frame = build(layer);

        let mut dmg = Damage::default();
        let baseline = dmg.plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            None, &frame, size, clear, 1, atlas, [0.0; 2], true, false, &[], &[], 0, true,
        );
        assert_eq!(baseline.plan, InlinePlan::All("no previous frame"));

        let dirty_plan = dmg.plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            Some(&frame), &frame, size, clear, 1, atlas, [0.0; 2], true, false, &dirty, &[], 0, true,
        );
        assert_eq!(
            dirty_plan.first_dirty_image,
            Some(2),
            "{label}: visible dirty image must record first_dirty_image"
        );
        assert_eq!(
            dirty_plan.plan,
            InlinePlan::Part {
                draw: super::RectList::single([99, 119, 202, 142]),
                present: super::RectList::single([99, 119, 301, 261]),
            },
            "{label}: dirty image must stay InlinePlan::Part clipped to layer_clip",
        );

        let next_plan = dmg.plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            Some(&frame), &frame, size, clear, 1, atlas, [0.0; 2], true, false, &[], &[], 0, true,
        );
        assert_eq!(
            next_plan.plan,
            InlinePlan::Part {
                draw: super::RectList::single([0, 0, 1, 1]),
                present: super::RectList::single([0, 0, 1, 1]),
            },
            "{label}: follow-up unchanged frame must remain partial without whole-redraw recovery",
        );
    }

    // 2. Non-pointwise / cached layers (`El::cache`, blur, shader, motion blur, drop shadow,
    //    turned) must still fail closed to `InlinePlan::All("image")`.
    let make_param_layer = |p3: f32| {
        let mut l = Instance::begin_layer([80.0, 100.0, 280.0, 200.0], layer_clip, LayerSpec::default());
        l.params[3] = p3;
        l
    };
    let rejected: [(&str, Instance); 6] = [
        ("El::cache (params[3] == 1.0)", make_param_layer(1.0)),
        (
            "blur (params[2] > 0.0)",
            Instance::begin_layer(
                [80.0, 100.0, 280.0, 200.0],
                layer_clip,
                LayerSpec { blur: 4.0, ..LayerSpec::default() },
            ),
        ),
        ("LAYER_SHADER_PARAM", make_param_layer(LAYER_SHADER_PARAM)),
        ("LAYER_MOTION_BLUR_PARAM", make_param_layer(LAYER_MOTION_BLUR_PARAM)),
        ("LAYER_DROP_SHADOW_PARAM", make_param_layer(LAYER_DROP_SHADOW_PARAM)),
        (
            "turned layer",
            Instance::begin_layer([80.0, 100.0, 280.0, 200.0], layer_clip, LayerSpec::default())
                .turned(0.25, [220.0, 200.0]),
        ),
    ];
    for (label, layer) in rejected {
        let frame = build(layer);
        let mut dmg = Damage::default();
        let _ = dmg.plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            None, &frame, size, clear, 1, atlas, [0.0; 2], true, false, &[], &[], 0, true,
        );
        let planned = dmg.plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            Some(&frame), &frame, size, clear, 1, atlas, [0.0; 2], true, false, &dirty, &[], 0, true,
        );
        assert_eq!(
            planned.plan,
            InlinePlan::All("image"),
            "{label}: dirty image must fail closed to InlinePlan::All(\"image\")",
        );
        assert_eq!(planned.first_dirty_image, None);
    }
}

#[test]
fn gpu_dirty_image_inside_pointwise_mask_and_fade_layers_keeps_retained_current_without_kept_behind() {
    use bytemuck::Zeroable;
    use crate::pixels::{ImageAtlas, Pixels};
    use crate::render::{
        Gpu, Instance, KIND_IMAGE, KIND_RECT, KeptDraw, LAYER_MASK_PARAM, LayerMaskDraw, LayerSpec,
        NO_CLIP, OFFSCREEN_FORMAT, Renderer, pack_fade, pack_u64_f32,
    };
    use rune_render_core::damaged::{LayerPartialMode, RetainedDamagePolicy};
    use super::InlinePlan;

    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render_fx::layers::register_layer_effects();
    let size = (320u32, 200u32);
    let clear = [0.05, 0.06, 0.08, 1.0];
    let layer_clip = [40.0, 32.0, 140.0, 128.0];
    let solid = |rgba: [u8; 4]| rgba.repeat(16 * 16);

    for (label, is_mask) in [
        ("LAYER_MASK_PARAM", true),
        ("LAYER_FADE_STOPS_PARAM", false),
    ] {
        let px = Pixels::from_rgba(16, 16, solid([255, 0, 0, 255]));
        let mut images = ImageAtlas::default();
        let placed = images.place(&px, [120.0, 112.0]).expect("place pixels");
        images.end_frame();

        let (layer_open, masks) = if is_mask {
            let draw = LayerMaskDraw::new(
                1,
                [30.0, 24.0, 120.0, 112.0],
                0.0,
                &[(0.0, 1.0), (1.0, 1.0)],
            );
            let mut open = Instance::begin_layer(
                [30.0, 24.0, 120.0, 112.0],
                layer_clip,
                LayerSpec { clip_radius: 10.0, ..LayerSpec::default() },
            );
            open.params[3] = LAYER_MASK_PARAM;
            open.uv = pack_u64_f32(draw.state_hash);
            (open, vec![draw])
        } else {
            let mut open = Instance::begin_layer(
                [30.0, 24.0, 120.0, 112.0],
                layer_clip,
                LayerSpec { clip_radius: 10.0, ..LayerSpec::default() },
            )
            .with_fade_stops([0.15, 0.85]);
            let clip_radii = open.fade[3];
            open.fade = pack_fade([0.0, 12.0, 0.0, 12.0], [0.0; 4], layer_clip);
            open.fade[3] = clip_radii;
            (open, Vec::new())
        };

        let instances = vec![
            Instance {
                rect: [0.0, 0.0, size.0 as f32, size.1 as f32],
                fill: clear,
                params: [0.0, KIND_RECT, 0.0, 1.0],
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            },
            layer_open,
            // Image intentionally extends outside `layer_clip` (`x = 30..150, y = 24..136`) so
            // localized damage clips to `[39, 31, 141, 129]`.
            Instance {
                rect: [30.0, 24.0, 120.0, 112.0],
                fill: [0.0, 0.0, 0.0, 1.0],
                params: [placed.page as f32, KIND_IMAGE, 0.0, 1.0],
                uv: placed.rect.map(|v| v as f32),
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            },
            Instance::end_layer(),
        ];

        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.set_retained_damage_policy(RetainedDamagePolicy::Standard);
        renderer.set_fade_stops([0.0; 2]);
        let mut atlas = crate::text::Atlas::new();
        let mut dmg = Damage::default();
        let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("pointwise-image-damage-target"),
            size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_DST
                | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let readback = rune_staging::Readback::new(&gpu.device, "pointwise-img-rb", size.0, size.1, 4);

        // Seed RetainedState to Current across the 2-frame priming sequence (`PrimeDirect` -> `Allocate`).
        for seed in 0..2u32 {
            renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
            renderer.set_layer_masks(&masks);
            renderer.next_instances(u64::from(seed) + 1, None, &instances);
            renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
            if seed == 0 {
                let p0 = dmg.plan_with_images_inline(
                    None, &instances, size, clear, 1, GlyphAtlas::of(&atlas), [0.0; 2], true, &[], 0, true,
                );
                assert_eq!(p0.plan, InlinePlan::All("no previous frame"));
            }
            renderer.arm_damage_culled(
                &gpu.device, &gpu.queue, &instances, &[[0, 0, size.0, size.1]], clear, size, OFFSCREEN_FORMAT, true,
            );
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            assert!(renderer.draw_armed(&mut enc, &view));
            assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Whole));
            renderer.submit(&gpu.queue, enc);
        }
        assert!(
            renderer.lock_damage().retained.is_current(),
            "{label}: retained frame must be Current after priming",
        );

        // Frame 2: in-place image update inside the pointwise layer -> plans InlinePlan::Part
        // clipped to `layer_clip`, executes `KeptDraw::Partial` with `LayerPartialMode::Pointwise`,
        // updates rendered pixels, and keeps `RetainedState::Current`.
        px.set(16, 16, solid([0, 255, 0, 255]));
        assert!(images.try_refresh_shown_in_place().is_some());
        let dirty = images.dirty_images();
        assert!(!dirty.as_rects().is_empty(), "{label}: expected dirty atlas rect");
        renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
        let p_dirty = dmg.plan_with_images_inline(
            renderer.last_instances(),
            &instances,
            size,
            clear,
            1,
            GlyphAtlas::of(&atlas),
            [0.0; 2],
            true,
            dirty.as_rects(),
            0,
            true,
        );
        assert_eq!(p_dirty.first_dirty_image, Some(2));
        let InlinePlan::Part { draw, present } = p_dirty.plan else {
            panic!("{label}: expected InlinePlan::Part on in-place image update, got {:?}", p_dirty.plan);
        };
        assert_eq!(draw.as_slice(), &[[39, 31, 102, 98]]);
        assert_eq!(present.as_slice(), &[[39, 31, 141, 129]]);

        renderer.set_layer_masks(&masks);
        renderer.next_instances(3, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
        assert_eq!(
            renderer.layers.hazards.entries.len(),
            1,
            "{label}: expected isolated layer hazard entry",
        );
        assert_eq!(
            renderer.layers.hazards.entries[0].partial_mode,
            LayerPartialMode::Pointwise,
            "{label}: layer must be certified LayerPartialMode::Pointwise",
        );
        renderer.arm_damage_culled(
            &gpu.device, &gpu.queue, &instances, draw.as_slice(), clear, size, OFFSCREEN_FORMAT, true,
        );
        renderer.note_armed_dirty_image(&instances, p_dirty.first_dirty_image);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        assert!(renderer.draw_armed(&mut enc, &view), "{label}: draw_armed must stay partial");
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Partial), "{label}: must draw KeptDraw::Partial");
        readback.copy_from(&mut enc, &tex);
        renderer.submit(&gpu.queue, enc);
        assert!(
            renderer.lock_damage().retained.is_current(),
            "{label}: RetainedState must stay Current after partial dirty-image draw",
        );
        let frame_bytes = readback.read(&gpu.device);
        let off = ((80 * size.0 + 90) * 4) as usize;
        let center = [frame_bytes[off], frame_bytes[off + 1], frame_bytes[off + 2], frame_bytes[off + 3]];
        assert!(
            center[1] > 200 && center[0] < 20 && center[2] < 20,
            "{label}: partial draw must update center pixel to green, got {center:?}",
        );

        // Frame 3: follow-up unchanged frame stays KeptDraw::Partial (zero KeptDraw::Whole
        // `"kept behind"` catch-up redraw) and preserves `RetainedState::Current`.
        renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
        let p_next = dmg.plan_with_images_inline(
            renderer.last_instances(),
            &instances,
            size,
            clear,
            1,
            GlyphAtlas::of(&atlas),
            [0.0; 2],
            true,
            &[],
            0,
            true,
        );
        let InlinePlan::Part { draw: next_draw, .. } = p_next.plan else {
            panic!("{label}: follow-up frame must stay InlinePlan::Part, got {:?}", p_next.plan);
        };
        renderer.set_layer_masks(&masks);
        renderer.next_instances(4, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, size);
        renderer.arm_damage_culled(
            &gpu.device, &gpu.queue, &instances, next_draw.as_slice(), clear, size, OFFSCREEN_FORMAT, true,
        );
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        assert!(renderer.draw_armed(&mut enc, &view), "{label}: follow-up draw_armed must stay partial");
        assert_eq!(
            renderer.damage_drawn(),
            Ok(KeptDraw::Partial),
            "{label}: follow-up frame must NOT fall back to KeptDraw::Whole (kept behind)",
        );
        renderer.submit(&gpu.queue, enc);
        assert!(
            renderer.lock_damage().retained.is_current(),
            "{label}: RetainedState must remain Current on follow-up frame",
        );
    }
}
