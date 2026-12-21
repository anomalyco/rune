//! Unit tests for reordered `Area::All` spatial clustering, unequal-length interior run skipping,
//! pointwise `LAYER_MASK_PARAM` / `LAYER_FADE_STOPS_PARAM` admission, and scoped scroll
//! `validate_stream`.

use bytemuck::Zeroable;

use crate::render::{
    Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_RECT, KIND_TRIANGLE,
    LAYER_FADE_STOPS_PARAM, LAYER_MASK_PARAM, LAYER_SHADER_PARAM, LayerSpec, NO_CLIP,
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
fn mk_cache_layer(rect: [f32; 4], clip: [f32; 4]) -> Instance {
    let mut layer = Instance::begin_layer(rect, clip, LayerSpec::default());
    layer.params[3] = 1.0;
    layer
}

fn push_cache_children(out: &mut Vec<Instance>, rect: [f32; 4], count: usize, tag_base: f32) {
    let cols = 40usize;
    for i in 0..count {
        let x = rect[0] + 4.0 + (i % cols) as f32 * 11.0;
        let y = rect[1] + 4.0 + (i / cols) as f32 * 10.5;
        out.push(mk_triangle(x, y, tag_base + i as f32));
    }
}

fn push_chrome_grid(out: &mut Vec<Instance>, count: usize, tag_base: f32) {
    for i in 0..count {
        let x = 20.0 + (i % 20) as f32 * 78.0;
        let y = 20.0 + (i / 20) as f32 * 96.0;
        out.push(mk_glyph(x, y, tag_base + i as f32));
    }
}

fn rects_area(rects: &[[u32; 4]]) -> u64 {
    rects.iter().map(|&r| super::super::area_u64(r)).sum()
}

fn assert_disjoint_and_covers(rects: &[[u32; 4]], targets: &[[u32; 4]], label: &str) {
    for a in 0..rects.len() {
        for b in a + 1..rects.len() {
            let (ra, rb) = (rects[a], rects[b]);
            assert!(
                !(ra[0] < rb[2] && rb[0] < ra[2] && ra[1] < rb[3] && rb[1] < ra[3]),
                "{label}: overlapping dirty rects {ra:?} and {rb:?} in {rects:?}"
            );
        }
    }
    for &t in targets {
        assert!(
            rects.iter().any(|&r| r[0] <= t[0] && r[1] <= t[1] && r[2] >= t[2] && r[3] >= t[3]),
            "{label}: target {t:?} not covered by {rects:?}"
        );
    }
}

#[test]
fn el_cache_three_disjoint_scopes_unelide_and_reelide_stay_partial_scrolled_and_stationary() {
    let size = (1600u32, 1000u32);
    let win_area = u64::from(size.0) * u64::from(size.1);
    let base_scopes = [
        [20.0, 20.0, 460.0, 390.0],
        [1120.0, 20.0, 460.0, 390.0],
        [570.0, 590.0, 460.0, 390.0],
    ];
    let build = |expanded: bool, dy: f32| -> Vec<Instance> {
        let mut out = Vec::with_capacity(if expanded { 5000 } else { 800 });
        for (idx, &raw) in base_scopes.iter().enumerate() {
            let rect = [raw[0], raw[1] + dy, raw[2], raw[3]];
            let clip = [rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]];
            out.push(mk_cache_layer(rect, clip));
            if expanded {
                push_cache_children(&mut out, rect, 1400, 10_000.0 * (idx + 1) as f32);
            }
            out.push(Instance::end_layer());
            if idx < 2 {
                push_chrome_grid(&mut out, 382, 50_000.0 + idx as f32 * 1_000.0);
            }
        }
        out
    };

    let mut s = Scratch::default();
    let stat_elided = build(false, 0.0);
    let stat_full = build(true, 0.0);
    assert_eq!(stat_elided.len(), 770);
    assert_eq!(stat_full.len(), 4970);

    let scroll_elided = build(false, 0.0);
    let scroll_full = build(true, 8.0);
    let stationary_targets = [[24, 24, 460, 390], [1124, 24, 1560, 390], [574, 594, 1010, 960]];
    let scrolled_targets = [[20, 20, 480, 418], [1120, 20, 1580, 418], [570, 590, 1030, 988]];

    for (label, old, new, targets) in [
        ("stationary unelide", &stat_elided, &stat_full, &stationary_targets),
        ("stationary re-elide", &stat_full, &stat_elided, &stationary_targets),
        ("scrolled unelide", &scroll_elided, &scroll_full, &scrolled_targets),
        ("scrolled re-elide", &scroll_full, &scroll_elided, &scrolled_targets),
    ] {
        let (area, why, _) = classify_changed(old, new, size, GlyphAtlas::default(), 0, &mut s);
        let Area::Rects(rects) = area else {
            panic!("{label} must stay Area::Rects instead of Area::Many/All, got {area:?} ({why})");
        };
        assert_eq!(rects.len(), 3, "{label}: expected 3 tight cache rects, got {rects:?}");
        assert_disjoint_and_covers(&rects, targets, label);
        let covered = rects_area(&rects);
        assert!(
            covered * 100 < win_area * 42,
            "{label}: dirty share too high ({:.1}%, rects={rects:?})",
            covered as f64 * 100.0 / win_area as f64
        );
    }
}

#[test]
fn el_cache_drain_fails_closed_on_nested_hazards() {
    let size = (1600u32, 1000u32);
    let s0 = [20.0, 20.0, 460.0, 390.0];
    let s1 = [1120.0, 590.0, 460.0, 390.0];
    let c0 = [20.0, 20.0, 480.0, 410.0];
    let c1 = [1120.0, 590.0, 1580.0, 980.0];

    let backdrop = Instance {
        rect: [60.0, 60.0, 40.0, 40.0],
        params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let effect = Instance {
        rect: [60.0, 60.0, 40.0, 40.0],
        params: [0.0, KIND_EFFECT, 4.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let blurred = Instance::begin_layer([60.0, 60.0, 40.0, 40.0], NO_CLIP, LayerSpec { blur: 4.0, ..Default::default() });
    let rotated = Instance::begin_layer([60.0, 60.0, 40.0, 40.0], NO_CLIP, LayerSpec::default()).turned(0.4, [80.0, 80.0]);
    let unknown = Instance { rect: [60.0, 60.0, 40.0, 40.0], params: [0.0, 99.0, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    let nan_rect = Instance { rect: [f32::NAN, 60.0, 40.0, 40.0], ..mk_rect(60.0, 60.0, 40.0, 40.0, 1.0) };

    let hazards: [(&str, Vec<Instance>); 6] = [
        ("backdrop_blur", vec![backdrop]),
        ("effect", vec![effect]),
        ("blurred_layer", vec![blurred, mk_rect(60.0, 60.0, 20.0, 20.0, 2.0), Instance::end_layer()]),
        ("rotated_layer", vec![rotated, mk_rect(60.0, 60.0, 20.0, 20.0, 3.0), Instance::end_layer()]),
        ("unknown_kind", vec![unknown]),
        ("nan_rect", vec![nan_rect]),
    ];

    let mut s = Scratch::default();
    for (name, hazard) in &hazards {
        for leading_stationary in [true, false] {
            let mut elided = Vec::new();
            let mut expanded = Vec::new();
            if !leading_stationary {
                elided.push(mk_rect(4.0, 4.0, 8.0, 8.0, 1.0));
                expanded.push(mk_rect(4.0, 4.0, 8.0, 8.0, 2.0));
            }
            elided.extend([mk_cache_layer(s0, c0), Instance::end_layer()]);
            expanded.push(mk_cache_layer(s0, c0));
            push_cache_children(&mut expanded, s0, 500, 100.0);
            expanded.extend_from_slice(hazard);
            push_cache_children(&mut expanded, s0, 900, 2000.0);
            expanded.push(Instance::end_layer());
            push_chrome_grid(&mut elided, 200, 40_000.0);
            push_chrome_grid(&mut expanded, 200, 40_000.0);
            elided.extend([mk_cache_layer(s1, c1), Instance::end_layer()]);
            expanded.push(mk_cache_layer(s1, c1));
            push_cache_children(&mut expanded, s1, 1400, 60_000.0);
            expanded.push(Instance::end_layer());

            assert_eq!(changed(&elided, &expanded, size, &mut s), Area::All, "{name} (leading={leading_stationary}) unelide must fail closed");
            assert_eq!(changed(&expanded, &elided, size, &mut s), Area::All, "{name} (leading={leading_stationary}) re-elide must fail closed");
        }
    }
}

#[test]
fn el_cache_resize_tightened_clip_and_nested_pointwise_layers_stay_sound_and_aligned() {
    let size = (1600u32, 1000u32);
    let win_area = u64::from(size.0) * u64::from(size.1);
    let mut s = Scratch::default();

    // 1. Grown/shrunk `El::cache` rect covers union of old and new bounds without dirtying chrome.
    let small_r = [40.0, 40.0, 200.0, 150.0];
    let big_r = [40.0, 40.0, 460.0, 390.0];
    let tail_r = [1120.0, 590.0, 460.0, 390.0];
    let mut old = vec![mk_cache_layer(small_r, NO_CLIP), Instance::end_layer()];
    push_chrome_grid(&mut old, 300, 1_000.0);
    old.extend([mk_cache_layer(tail_r, NO_CLIP), Instance::end_layer()]);

    let mut new = vec![mk_cache_layer(big_r, NO_CLIP)];
    push_cache_children(&mut new, big_r, 1400, 5_000.0);
    new.push(Instance::end_layer());
    push_chrome_grid(&mut new, 300, 1_000.0);
    new.push(mk_cache_layer(tail_r, NO_CLIP));
    push_cache_children(&mut new, tail_r, 1400, 9_000.0);
    new.push(Instance::end_layer());

    for (label, a, b) in [("grow unelide", &old, &new), ("shrink re-elide", &new, &old)] {
        let Area::Rects(rects) = changed(a, b, size, &mut s) else {
            panic!("{label} must stay Area::Rects");
        };
        assert_eq!(rects.len(), 2, "{label}: {rects:?}");
        assert_disjoint_and_covers(&rects, &[[40, 40, 500, 430], [1124, 594, 1560, 960]], label);
        assert!(rects_area(&rects) * 100 < win_area * 30, "{label}: {rects:?}");
    }

    // 2. Tightened clip on re-elide still covers the full previously clipped region.
    let wide_clip = [40.0, 40.0, 460.0, 340.0];
    let tight_clip = [40.0, 40.0, 200.0, 180.0];
    let mut wide = vec![mk_cache_layer(big_r, wide_clip)];
    push_cache_children(&mut wide, big_r, 1400, 15_000.0);
    wide.push(Instance::end_layer());
    push_chrome_grid(&mut wide, 300, 20_000.0);
    wide.push(mk_cache_layer(tail_r, NO_CLIP));
    push_cache_children(&mut wide, tail_r, 1400, 25_000.0);
    wide.push(Instance::end_layer());

    let mut tight = vec![mk_cache_layer(big_r, tight_clip), Instance::end_layer()];
    push_chrome_grid(&mut tight, 300, 20_000.0);
    tight.extend([mk_cache_layer(tail_r, NO_CLIP), Instance::end_layer()]);

    let Area::Rects(clip_rects) = changed(&wide, &tight, size, &mut s) else {
        panic!("tightened clip re-elide must stay Area::Rects");
    };
    assert_disjoint_and_covers(&clip_rects, &[[40, 40, 460, 340], [1124, 594, 1560, 960]], "tightened clip");
    assert!(rects_area(&clip_rects) * 100 < win_area * 30, "tightened clip leaked into chrome: {clip_rects:?}");

    // 3. Nested pointwise layers inside `El::cache` do not stop draining early on inner LayerEnd.
    let inner_a = Instance::begin_layer([60.0, 60.0, 400.0, 320.0], wide_clip, LayerSpec { opacity: 0.9, ..Default::default() });
    let inner_b = Instance::begin_layer([80.0, 80.0, 360.0, 280.0], wide_clip, LayerSpec { opacity: 0.8, ..Default::default() });
    let mut nested_full = vec![mk_cache_layer(big_r, wide_clip), inner_a, inner_b];
    push_cache_children(&mut nested_full, [80.0, 80.0, 360.0, 280.0], 200, 30_000.0);
    nested_full.extend([Instance::end_layer(), Instance::end_layer()]);
    push_cache_children(&mut nested_full, big_r, 1200, 35_000.0);
    nested_full.push(Instance::end_layer());
    push_chrome_grid(&mut nested_full, 300, 40_000.0);
    nested_full.push(mk_cache_layer(tail_r, NO_CLIP));
    push_cache_children(&mut nested_full, tail_r, 1200, 45_000.0);
    nested_full.push(Instance::end_layer());

    let mut nested_elided = vec![mk_cache_layer(big_r, wide_clip), Instance::end_layer()];
    push_chrome_grid(&mut nested_elided, 300, 40_000.0);
    nested_elided.extend([mk_cache_layer(tail_r, NO_CLIP), Instance::end_layer()]);

    let Area::Rects(n_rects) = changed(&nested_elided, &nested_full, size, &mut s) else {
        panic!("nested pointwise layer inside El::cache must stay Area::Rects");
    };
    assert_eq!(n_rects.len(), 2, "inner LayerEnd must not terminate drain early: {n_rects:?}");
    assert!(rects_area(&n_rects) * 100 < win_area * 30, "nested pointwise leaked: {n_rects:?}");
}

#[test]
fn prefix_clips_overflow_fallback_union_and_suffix_trimmed_outer_layer() {
    let size = (1600u32, 1000u32);
    let win_area = u64::from(size.0) * u64::from(size.1);

    // 1. Direct `try_cluster_middle` on the exact same non-empty unequal slices with finite
    //    geometry succeeds at `prefix_clips.len() == 8` (`MAX_LAYER_DEPTH`) and returns `Fallback`
    //    at `9`, proving the depth cap (not empty slices) triggers `Fallback`.
    let outer = Instance::begin_layer([0.0, 0.0, 1600.0, 1000.0], NO_CLIP, LayerSpec::default());
    let deep_clips = [[0, 0, 1600, 1000]; 9];
    let dir_prefix: Vec<Instance> = std::iter::repeat_n(outer, 8).collect();
    let dir_old = [mk_rect(20.0, 20.0, 20.0, 20.0, 1.0)];
    let dir_new = [mk_rect(20.0, 20.0, 20.0, 20.0, 2.0), mk_rect(50.0, 20.0, 20.0, 20.0, 3.0)];
    let dir_suffix: Vec<Instance> = std::iter::repeat_n(Instance::end_layer(), 8).collect();
    let mut scratch = Vec::new();
    let ctx_ok = super::ClusterCtx { size, prefix_clips: &deep_clips[..8], max_area: win_area / 2, is_reordered: false };
    assert!(matches!(
        super::try_cluster_middle(&dir_prefix, &dir_old, &dir_new, &dir_suffix, ctx_ok, &[], &mut scratch),
        super::ClusterOutcome::Clustered(_)
    ));
    let ctx_over = super::ClusterCtx { size, prefix_clips: &deep_clips, max_area: win_area / 2, is_reordered: false };
    assert!(matches!(
        super::try_cluster_middle(&dir_prefix, &dir_old, &dir_new, &dir_suffix, ctx_over, &[], &mut scratch),
        super::ClusterOutcome::Fallback
    ));

    // 2. 9-deep prefix triggers `accumulate_unequal_union` fallback: closing ALL 9 prefix layers
    //    inside `mid` leaves both stacks empty before the trailing sibling at [300..340, 260..300]
    //    (outside `inner_clip`), proving `UnionCtx::prefix_clip` is not left stale after the final
    //    pop and distant chrome stays untouched. Also verifies `±INFINITY` geometry and unmatched
    //    trailing `LayerEnd` in `suffix` (when `prefix_floor == 0`) fail closed to `Area::All`.
    let inner_clip = [20.0, 20.0, 240.0, 220.0];
    let inner_cache = mk_cache_layer([20.0, 20.0, 220.0, 200.0], inner_clip);
    let inner_cache2 = mk_cache_layer([20.0, 240.0, 200.0, 120.0], [20.0, 240.0, 220.0, 360.0]);
    let build_deep = |expanded: bool, outer_closes: usize, trailing_end: bool, inject: Option<Instance>, sib_tag: f32| -> Vec<Instance> {
        let mut out: Vec<Instance> = std::iter::repeat_n(outer, 8).collect();
        out.push(inner_cache);
        if expanded {
            push_cache_children(&mut out, [20.0, 20.0, 220.0, 200.0], 500, 1_000.0);
            if let Some(inst) = inject {
                out.push(inst);
            }
            push_cache_children(&mut out, [20.0, 20.0, 220.0, 200.0], 600, 2_000.0);
        }
        out.push(Instance::end_layer());
        push_chrome_grid(&mut out, 200, 50_000.0);
        out.push(inner_cache2);
        if expanded {
            push_cache_children(&mut out, [20.0, 240.0, 200.0, 120.0], 100, 5_000.0);
        }
        out.push(Instance::end_layer());
        out.extend(std::iter::repeat_n(Instance::end_layer(), outer_closes));
        out.push(mk_rect(300.0, 260.0, 40.0, 40.0, sib_tag));
        if trailing_end {
            out.push(Instance::end_layer());
        }
        out
    };
    let mut s = Scratch::default();
    let deep_elided = build_deep(false, 8, false, None, 1.0);
    let deep_full = build_deep(true, 8, false, None, 2.0);
    let Area::Rects(fb_rects) = changed(&deep_elided, &deep_full, size, &mut s) else {
        panic!("9-deep fallback union with all 9 prefix layers closed must stay Area::Rects");
    };
    assert_disjoint_and_covers(&fb_rects, &[[300, 260, 340, 300]], "sibling after all 9 prefix layers closed");
    assert!(
        fb_rects.iter().all(|&r| r[2] < 500 && r[3] < 400),
        "fallback union must not drag into distant chrome: {fb_rects:?}"
    );
    assert_eq!(
        changed(&build_deep(false, 7, false, None, 1.0), &build_deep(true, 7, false, None, 2.0), size, &mut s),
        Area::All,
        "unclosed 9-deep prefix layer must fail closed to Area::All"
    );
    assert_eq!(
        changed(&build_deep(false, 8, true, None, 1.0), &build_deep(true, 8, true, None, 2.0), size, &mut s),
        Area::All,
        "unmatched trailing LayerEnd in suffix after closing 9-deep prefix must fail closed to Area::All"
    );
    for (label, bad) in [
        ("pos_inf_rect", mk_rect(f32::INFINITY, 40.0, 10.0, 10.0, 9.0)),
        ("neg_inf_rect", mk_rect(f32::NEG_INFINITY, 40.0, 10.0, 10.0, 9.0)),
        ("inf_clip", Instance { clip: [0.0, 0.0, f32::INFINITY, 100.0], ..mk_rect(40.0, 40.0, 10.0, 10.0, 9.0) }),
    ] {
        let bad_full = build_deep(true, 8, false, Some(bad), 2.0);
        assert_eq!(changed(&deep_elided, &bad_full, size, &mut s), Area::All, "9-deep {label} unelide must fail closed");
        assert_eq!(changed(&bad_full, &deep_elided, size, &mut s), Area::All, "9-deep {label} re-elide must fail closed");
    }

    // 3. Unmatched trailing `LayerEnd` in `suffix` when the sole prefix layer closed in `mid`
    //    (`[L, End, A, End]` vs `[L, 1400 children, End, B, End]`) must fail closed in clustering.
    let c0 = [20.0, 20.0, 460.0, 390.0];
    let l0 = mk_cache_layer(c0, [20.0, 20.0, 480.0, 410.0]);
    let mut trail_old = vec![l0, Instance::end_layer(), mk_rect(520.0, 40.0, 20.0, 20.0, 1.0)];
    let mut trail_new = vec![l0];
    push_cache_children(&mut trail_new, c0, 1400, 30_000.0);
    trail_new.extend([Instance::end_layer(), mk_rect(520.0, 40.0, 20.0, 20.0, 2.0)]);
    assert!(
        matches!(changed(&trail_old, &trail_new, size, &mut s), Area::Rects(_)),
        "balanced prefix-closed transition without extra trailing LayerEnd must stay Area::Rects"
    );
    trail_old.push(Instance::end_layer());
    trail_new.push(Instance::end_layer());
    assert_eq!(
        changed(&trail_old, &trail_new, size, &mut s),
        Area::All,
        "unmatched trailing LayerEnd in suffix after prefix closed must fail closed to Area::All"
    );

    // 4. Outer enclosing prefix layer (depth 2 -> prefix_floor 1) + suffix-trimmed trailing LayerEnd.
    let s0 = [20.0, 20.0, 400.0, 300.0];
    let s1 = [1100.0, 620.0, 400.0, 300.0];
    let build_wrapped = |expanded: bool, close_outer: bool| -> Vec<Instance> {
        let mut out = vec![outer, mk_cache_layer(s0, NO_CLIP)];
        if expanded {
            push_cache_children(&mut out, s0, 1200, 70_000.0);
        }
        out.push(Instance::end_layer());
        push_chrome_grid(&mut out, 250, 80_000.0);
        out.push(mk_cache_layer(s1, NO_CLIP));
        if expanded {
            push_cache_children(&mut out, s1, 1200, 90_000.0);
        }
        out.push(Instance::end_layer());
        if close_outer {
            out.push(Instance::end_layer());
        }
        out
    };
    let Area::Rects(w_rects) = changed(&build_wrapped(false, true), &build_wrapped(true, true), size, &mut s) else {
        panic!("outer prefix layer + suffix-trimmed trailing LayerEnd must stay Area::Rects");
    };
    assert_eq!(w_rects.len(), 2, "wrapped scopes must stay disjoint: {w_rects:?}");
    assert!(rects_area(&w_rects) * 100 < win_area * 25, "wrapped scopes leaked: {w_rects:?}");
    assert_eq!(
        changed(&build_wrapped(false, false), &build_wrapped(true, false), size, &mut s),
        Area::All,
        "missing outer prefix closing LayerEnd in suffix must fail closed to Area::All"
    );
}