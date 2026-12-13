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
