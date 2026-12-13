//! Unit tests for reordered `Area::All` spatial clustering, unequal-length interior run skipping,
//! pointwise `LAYER_MASK_PARAM` / `LAYER_FADE_STOPS_PARAM` admission, and scoped scroll
//! `validate_stream`.

use bytemuck::Zeroable;

use crate::render::{
    Instance, KIND_BACKDROP_BLUR, KIND_GLYPH, KIND_RECT, KIND_TRIANGLE, LAYER_FADE_STOPS_PARAM,
    LAYER_MASK_PARAM, LAYER_SHADER_PARAM, LayerSpec, NO_CLIP,
};

use super::super::super::*;

fn mk_rect(x: f32, y: f32, w: f32, h: f32, tag: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [tag * 0.01, 0.3, 0.6, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn mk_glyph(x: f32, y: f32, tag: f32) -> Instance {
    Instance {
        rect: [x, y, 8.0, 14.0],
        fill: [0.9, 0.9, 0.9, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [tag, 0.0, 8.0, 14.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn mk_triangle(x: f32, y: f32, tag: f32) -> Instance {
    Instance {
        rect: [x, y, 8.0, 12.0],
        radii: [x, y + 12.0, x + 8.0, y + 12.0],
        fill: [0.2, 0.7, 0.9, 1.0],
        border: [x + 4.0, y, tag, 0.0],
        params: [0.0, KIND_TRIANGLE, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

#[test]
fn reordered_sub_many_disjoint_regions_cluster_instead_of_whole_frame() {
    let size = (1600u32, 1000u32);
    let mut old = Vec::new();
    let mut new = Vec::new();

    // Top band (24 rects at y=20..44) + large untouched middle body (300 glyphs at y=200..700)
    // + bottom band (24 triangles at y=920..944). Total changed <= MANY, with top/bottom swapped.
    let top_band: Vec<Instance> = (0..24)
        .map(|i| mk_rect(20.0 + i as f32 * 14.0, 20.0, 10.0, 16.0, 10.0 + i as f32))
        .collect();
    let middle_body: Vec<Instance> = (0..300)
        .map(|i| mk_glyph(120.0 + (i % 40) as f32 * 28.0, 200.0 + (i / 40) as f32 * 60.0, 1000.0 + i as f32))
        .collect();
    let bot_band: Vec<Instance> = (0..24)
        .map(|i| mk_triangle(1100.0 + i as f32 * 12.0, 920.0, 200.0 + i as f32))
        .collect();

    old.extend_from_slice(&top_band);
    old.extend_from_slice(&middle_body);
    old.extend_from_slice(&bot_band);

    // Reorder the bottom band ahead of top while keeping `middle_body` intact in between.
    new.extend_from_slice(&bot_band);
    new.extend_from_slice(&middle_body);
    new.extend_from_slice(&top_band);

    let mut s = Scratch::default();
    let (area, why, _) = classify_changed(&old, &new, size, GlyphAtlas::default(), 0, &mut s);
    let Area::Rects(rects) = area else {
        panic!("reordered <= MANY disjoint bands must cluster, got {area:?} ({why})");
    };
    assert_eq!(rects.len(), 2, "expected 2 tight disjoint rects: {rects:?}");
    assert!(
        rects.iter().all(|&r| r[3] < 120 || r[1] > 860),
        "static middle body must stay clean: {rects:?}"
    );
}

#[test]
fn unequal_length_streaming_skips_unchanged_interior_instead_of_blowing_most() {
    let size = (1600u32, 1000u32);
    // Simulate streaming +1 glyph near top-left while a large static middle fills > 70% of the
    // viewport and bottom-right PerfPanel updates 20 bars and reorders 2 markers.
    let static_middle: Vec<Instance> = (0..400)
        .map(|i| mk_glyph(80.0 + (i % 40) as f32 * 36.0, 120.0 + (i / 40) as f32 * 70.0, 500.0 + i as f32))
        .collect();
    let top_a = mk_glyph(24.0, 24.0, 1.0);
    let top_b = mk_glyph(34.0, 24.0, 2.0);
    let top_extra = mk_glyph(44.0, 24.0, 3.0);

    let mut old = vec![top_a, top_b];
    old.extend_from_slice(&static_middle);
    for i in 0..20 {
        old.push(mk_rect(1200.0 + i as f32 * 14.0, 920.0, 10.0, 24.0, 1.0 + i as f32));
    }

    // Reorder `top_b, top_a` and insert `top_extra` (+1 length delta) + edit bottom bars.
    let mut new = vec![top_b, top_a, top_extra];
    new.extend_from_slice(&static_middle);
    for i in 0..20 {
        new.push(mk_rect(1200.0 + i as f32 * 14.0, 920.0, 10.0, 28.0, 50.0 + i as f32));
    }

    let mut s = Scratch::default();
    let (area, why, _) = classify_changed(&old, &new, size, GlyphAtlas::default(), 0, &mut s);
    let Area::Rects(rects) = area else {
        panic!("unequal-len streaming reorder must skip unchanged interior, got {area:?} ({why})");
    };
    assert_eq!(rects.len(), 2, "expected top streaming + bottom panel rects: {rects:?}");
    let total_area: u64 = rects.iter().map(|&r| super::super::area_u64(r)).sum();
    assert!(
        total_area * 10 < u64::from(size.0) * u64::from(size.1),
        "static middle must not be dirtied (total_area={total_area}, rects={rects:?})"
    );
}

#[test]
fn layer_is_in_place_admits_mask_and_fade_stops_and_rejects_non_pointwise() {
    let base = Instance::begin_layer([40.0, 40.0, 240.0, 80.0], NO_CLIP, LayerSpec::default());

    let mut mask_layer = base;
    mask_layer.params[3] = LAYER_MASK_PARAM;
    assert!(super::super::layer_is_in_place(&mask_layer));

    let mut fade_layer = base;
    fade_layer.params[3] = LAYER_FADE_STOPS_PARAM;
    assert!(super::super::layer_is_in_place(&fade_layer));

    let mut shader_layer = base;
    shader_layer.params[3] = LAYER_SHADER_PARAM;
    assert!(!super::super::layer_is_in_place(&shader_layer));

    let blurred = Instance::begin_layer(
        [40.0, 40.0, 240.0, 80.0],
        NO_CLIP,
        LayerSpec { blur: 4.0, ..Default::default() },
    );
    assert!(!super::super::layer_is_in_place(&blurred));

    // Clustering a reordered slice containing balanced `LAYER_MASK_PARAM` and
    // `LAYER_FADE_STOPS_PARAM` layers stays partial instead of failing closed to Area::All.
    let size = (1600u32, 1000u32);
    let mut old = vec![mask_layer];
    for i in 0..20 {
        old.push(mk_rect(50.0 + i as f32 * 10.0, 50.0, 8.0, 20.0, 1.0 + i as f32));
    }
    old.push(Instance::end_layer());
    old.push(fade_layer);
    for i in 0..20 {
        old.push(mk_rect(1200.0 + i as f32 * 10.0, 900.0, 8.0, 20.0, 40.0 + i as f32));
    }
    old.push(Instance::end_layer());

    let mut new = vec![fade_layer];
    for i in 0..20 {
        new.push(mk_rect(1200.0 + i as f32 * 10.0, 900.0, 8.0, 20.0, 40.0 + i as f32));
    }
    new.push(Instance::end_layer());
    new.push(mask_layer);
    for i in 0..20 {
        new.push(mk_rect(50.0 + i as f32 * 10.0, 50.0, 8.0, 20.0, 1.0 + i as f32));
    }
    new.push(Instance::end_layer());

    let mut s = Scratch::default();
    let Area::Rects(rects) = changed(&old, &new, size, &mut s) else {
        panic!("pointwise mask + fade-stops layers must stay partial");
    };
    assert_eq!(rects.len(), 2);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn scroll_validate_stream_allows_disjoint_edge_mask_and_blur_while_rejecting_overlap() {
    let size = (1280u32, 720u32);
    let clear = [0.06, 0.07, 0.09, 1.0];
    let atlas = GlyphAtlas::default();
    let vp_clip = [300.0, 80.0, 1260.0, 700.0];

    let build = |scroll_y: f32, blur_rect: [f32; 4]| {
        let mut out = Vec::new();
        // Unchanged prefix: sidebar Drum (`LAYER_MASK_PARAM`) in x=[10..200], completely disjoint
        // from the right-hand chat scroll viewport [300..1260, 80..700].
        let mut drum = Instance::begin_layer([10.0, 100.0, 180.0, 40.0], [10.0, 100.0, 190.0, 140.0], LayerSpec::default());
        drum.params[3] = LAYER_MASK_PARAM;
        out.push(drum);
        out.push(mk_glyph(24.0, 110.0, 901.0));
        out.push(Instance::end_layer());
        // Unchanged prefix: BackdropBlur placed at `blur_rect`.
        out.push(Instance {
            rect: blur_rect,
            params: [4.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        });
        // Scrolling chat rows inside [300..1260, 80..700].
        for row in 0..48usize {
            let y = 80.0 + row as f32 * 24.0 - scroll_y;
            if y + 24.0 <= 80.0 || y >= 700.0 {
                continue;
            }
            out.push(Instance {
                rect: [316.0, y + 2.0, 920.0, 20.0],
                fill: [0.12 + (row % 5) as f32 * 0.02, 0.14, 0.18, 1.0],
                params: [0.0, KIND_RECT, 0.0, 1.0],
                clip: vp_clip,
                ..Instance::zeroed()
            });
            for col in 0..6usize {
                out.push(Instance {
                    rect: [324.0 + col as f32 * 24.0, y + 5.0, 8.0, 14.0],
                    fill: [0.9, 0.9, 0.9, 1.0],
                    params: [0.0, KIND_GLYPH, 0.0, 1.0],
                    uv: [(row * 16 + col) as f32, 0.0, 8.0, 14.0],
                    clip: vp_clip,
                    ..Instance::zeroed()
                });
            }
        }
        out
    };

    // 1. Disjoint header BackdropBlur [10..200, 10..40] + sidebar Drum -> emits Plan::ScrollBlit!
    let f0 = build(0.0, [10.0, 10.0, 190.0, 30.0]);
    let f1 = build(24.0, [10.0, 10.0, 190.0, 30.0]);
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &f0, size, clear, 1, atlas, [0.0; 2], true, false);
    assert!(
        matches!(
            dmg.plan_with(Some(&f0), &f1, size, clear, 1, atlas, [0.0; 2], true, false),
            Plan::ScrollBlit { .. }
        ),
        "disjoint sidebar mask layer + header backdrop blur must allow GPU ScrollBlit"
    );

    // 2. Overlapping BackdropBlur [400..600, 200..300] -> fails closed to Plan::All!
    let o0 = build(0.0, [400.0, 200.0, 200.0, 100.0]);
    let o1 = build(24.0, [400.0, 200.0, 200.0, 100.0]);
    let mut dmg_o = Damage::default();
    let _ = dmg_o.plan_with(None, &o0, size, clear, 1, atlas, [0.0; 2], true, false);
    assert!(
        matches!(
            dmg_o.plan_with(Some(&o0), &o1, size, clear, 1, atlas, [0.0; 2], true, false),
            Plan::All(_)
        ),
        "overlapping backdrop blur must fail closed to Plan::All"
    );
}

#[test]
fn non_overlapping_glyph_clusters_30_to_50_pct_stay_partial_below_most() {
    let size = (1600u32, 1000u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let atlas = GlyphAtlas::default();
    let total_area = (size.0 as f32) * (size.1 as f32);

    // Build a ~42.8% viewport scrolled text panel (`x=39..1045, y=139..819` -> 684k px^2 = 42.8%,
    // above the old 27% cliff and below 60% MOST) with realistic contiguous text spacing
    // (`dx=12 px` -> 2 px quad gap, `dy_row=20 px` -> 4 px quad gap, well under diff's 16 px
    // `near` merge threshold so all panel buckets merge into 1 rect) plus a tiny chrome spinner in
    // the far top-right (`x=1479..1525, y=23..39`) whose naive union spans ~73.9% > MOST.
    let build = |dy: f32, spin_tag: f32| -> Vec<Instance> {
        let mut out = Vec::with_capacity(2900);
        // Far top-right chrome spinner (small glyph cluster).
        for k in 0..4 {
            out.push(mk_glyph(1480.0 + k as f32 * 12.0, 24.0, spin_tag + k as f32));
        }
        // Static left/bottom/right margins stay untouched outside the two dirty clusters.
        for row in 0..34usize {
            let y = 140.0 + row as f32 * 20.0 + dy;
            for col in 0..84usize {
                let x = 40.0 + col as f32 * 12.0;
                out.push(mk_glyph(x, y, 100.0 + (row * 84 + col) as f32 + dy));
            }
        }
        out
    };

    let f0 = build(0.0, 1.0);
    let f1 = build(4.0, 50.0);
    let mut scratch = Scratch::default();
    let Area::Rects(rects) = changed(&f0, &f1, size, &mut scratch) else {
        panic!("30-50% glyph panel + disjoint chrome spinner must stay clustered partial damage");
    };
    assert_eq!(rects.len(), 2, "expected 2 disjoint rects (panel + spinner), got {rects:?}");
    let covered: u64 = rects
        .iter()
        .map(|r| u64::from(r[2] - r[0]) * u64::from(r[3] - r[1]))
        .sum();
    let share = covered as f32 / total_area;
    assert!(
        (0.30..=0.55).contains(&share),
        "expected clustered coverage in 30..=55% of window area, got {:.1}% ({rects:?})",
        share * 100.0
    );

    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &f0, size, clear, 1, atlas, [0.0; 2], true, false);
    assert!(
        matches!(
            dmg.plan_with(Some(&f0), &f1, size, clear, 1, atlas, [0.0; 2], true, false),
            Plan::Part { .. }
        ),
        "Damage::plan_with must return Plan::Part for ~42% glyph panel + disjoint spinner"
    );

    // Exceeding MOST (> 60%) still escalates cleanly to Area::Many.
    let build_over_most = |dy: f32| -> Vec<Instance> {
        let mut out = Vec::with_capacity(5400);
        for row in 0..48usize {
            let y = 20.0 + row as f32 * 19.0 + dy;
            for col in 0..110usize {
                let x = 20.0 + col as f32 * 12.0;
                out.push(mk_glyph(x, y, 500.0 + (row * 110 + col) as f32 + dy));
            }
        }
        out
    };
    assert_eq!(
        changed(&build_over_most(0.0), &build_over_most(4.0), size, &mut scratch),
        Area::Many,
        "glyph updates exceeding MOST (60%) must still escalate to Area::Many"
    );
}