//! Tests for dense plain-root primitive spatial clustering (`> MANY` disjoint clusters),
//! pixel-exact CPU & retained GPU `KeptDraw::Partial` parity, and whole-frame guards for
//! in-place glyph atlas overwrites and global scroll-fade stop curve changes.

use bytemuck::Zeroable;

use super::*;
use crate::render::{
    KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_RECT, KIND_SEGMENT, KIND_TRIANGLE,
    LayerSpec, NO_CLIP, cpu_boot,
};

fn mk_rect(x: f32, y: f32, w: f32, h: f32, tag: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [tag, 0.25, 0.5, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn mk_glyph(x: f32, y: f32, uv: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, 16.0, 16.0],
        fill: [1.0; 4],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv,
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn mk_triangle(x: f32, y: f32, w: f32, h: f32, clip: [f32; 4], tag: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        radii: [x, y + h, x + w, y + h],
        uv: [x + w * 0.5, y, 0.0, 0.0],
        fill: [tag, 0.45, 0.85, 1.0],
        params: [7.0, KIND_TRIANGLE, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    }
}

fn mk_segment(x0: f32, y0: f32, x1: f32, y1: f32, tag: f32) -> Instance {
    let lo_x = x0.min(x1) - 2.0;
    let lo_y = y0.min(y1) - 2.0;
    Instance {
        rect: [lo_x, lo_y, (x1 - x0).abs() + 4.0, (y1 - y0).abs() + 4.0],
        radii: [x0, y0, x1, y1],
        fill: [tag, 0.75, 0.3, 1.0],
        params: [1.5, KIND_SEGMENT, 1.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn assert_disjoint_valid_rects(rects: &[[u32; 4]], size: (u32, u32), label: &str) {
    assert!(!rects.is_empty(), "{label}: expected non-empty rects");
    assert!(rects.len() <= RECTS, "{label}: exceeded RECTS ({RECTS}): {rects:?}");
    for (i, &r) in rects.iter().enumerate() {
        assert!(r[0] < r[2] && r[2] <= size.0 && r[1] < r[3] && r[3] <= size.1, "{label}: invalid rect {r:?}");
        for &q in &rects[i + 1..] {
            let overlap = r[0] < q[2] && q[0] < r[2] && r[1] < q[3] && q[1] < r[3];
            assert!(!overlap, "{label}: overlapping rects {r:?} and {q:?} in {rects:?}");
        }
    }
}

fn rects_cover(rects: &[[u32; 4]], target: [u32; 4]) -> bool {
    rects.iter().any(|&r| r[0] <= target[0] && r[1] <= target[1] && r[2] >= target[2] && r[3] >= target[3])
}

/// Builds three 320x240 dense disjoint sparkline frames (`> MANY` changed primitives across top
/// and bottom chart bands with a static middle card between them) for CPU and GPU parity tests.
fn build_parity_sparkline_frames() -> (Vec<Instance>, Vec<Instance>, Vec<Instance>) {
    let tri = |x: f32, y: f32, w: f32, h: f32, fill: [f32; 4], clip: [f32; 4]| Instance {
        rect: [x, y, w, h],
        radii: [x, y + h, x + w, y + h],
        uv: [x + w * 0.5, y, 0.0, 0.0],
        fill,
        params: [7.0, KIND_TRIANGLE, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    };
    let seg = |x0: f32, y0: f32, x1: f32, y1: f32, fill: [f32; 4]| Instance {
        rect: [x0.min(x1) - 2.0, y0.min(y1) - 2.0, (x1 - x0).abs() + 4.0, (y1 - y0).abs() + 4.0],
        radii: [x0, y0, x1, y1],
        fill,
        params: [1.5, KIND_SEGMENT, 1.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let rect = |x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]| Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let bg = rect(0.0, 0.0, 320.0, 240.0, [0.08, 0.09, 0.12, 1.0]);
    let mid_card = rect(20.0, 96.0, 280.0, 48.0, [0.15, 0.17, 0.22, 1.0]);
    let top_clip = [14.25, 11.5, 304.75, 41.25];
    let build = |phase: f32, include_top: bool, bot_dx: f32| -> Vec<Instance> {
        let mut out = Vec::with_capacity(1100);
        out.push(bg);
        out.push(mid_card);
        if include_top {
            for i in 0..540usize {
                let x = 12.0 + (i % 90) as f32 * 3.2;
                let y = 10.0 + (i / 90) as f32 * 4.0;
                let c = if phase == 0.0 { [0.2, 0.75, 0.95, 1.0] } else { [0.95, 0.55, 0.2, 1.0] };
                out.push(tri(x, y, 3.0, 5.0, c, top_clip));
            }
            for k in 0..4usize {
                let y = 14.0 + k as f32 * 6.0 + phase;
                out.push(seg(16.0, y, 300.0, y + 2.0, [0.9, 0.95, 1.0, 1.0]));
            }
        }
        for i in 0..540usize {
            let x = 12.0 + bot_dx + (i % 90) as f32 * 3.2;
            let y = 196.0 + (i / 90) as f32 * 4.0;
            let c = if phase == 0.0 { [0.35, 0.9, 0.5, 1.0] } else { [0.85, 0.35, 0.9, 1.0] };
            out.push(tri(x, y, 3.0, 5.0, c, NO_CLIP));
        }
        for k in 0..4usize {
            out.push(rect(16.0 + bot_dx + k as f32 * 70.0, 222.0, 56.0, 4.0, [0.7 + phase * 0.2, 0.8, 0.9, 1.0]));
        }
        out
    };
    (build(0.0, true, 0.0), build(1.0, true, 0.0), build(0.0, false, 4.0))
}

#[test]
fn dense_disjoint_sparklines_cluster_and_adversarial_hazards_fail_closed() {
    let size = (1600u32, 1000u32);
    let build_sparkline_band = |y_base: f32, count: usize, tag_base: f32, clip: [f32; 4]| -> Vec<Instance> {
        (0..count)
            .map(|i| {
                let x = 40.0 + (i % 150) as f32 * 8.0;
                let y = y_base + (i / 150) as f32 * 14.0;
                mk_triangle(x, y, 7.0, 12.0, clip, tag_base + i as f32)
            })
            .collect()
    };

    // 1. Disjoint top + bottom sparkline clusters changing > 1,024 triangles (600 top + 600 bottom)
    //    with static middle content between them -> 2 tight disjoint dirty rects (NOT Area::All!).
    let mid_static: Vec<Instance> = (0..64usize)
        .map(|i| mk_rect(100.0 + (i % 16) as f32 * 80.0, 320.0 + (i / 16) as f32 * 90.0, 60.0, 40.0, 50.0 + i as f32))
        .collect();
    let build_dashboard = |phase: f32| -> Vec<Instance> {
        let mut v = Vec::with_capacity(1300);
        v.extend(build_sparkline_band(32.0, 600, 100.0 + phase * 1000.0, NO_CLIP));
        v.push(mk_segment(44.0, 40.0 + phase, 1220.0, 76.0 + phase, 9.0 + phase));
        v.extend_from_slice(&mid_static);
        v.extend(build_sparkline_band(860.0, 600, 2000.0 + phase * 1000.0, NO_CLIP));
        v.push(mk_rect(40.0, 922.0, 1200.0, 8.0, 0.2 + phase * 0.1));
        v
    };
    let old = build_dashboard(0.0);
    let new = build_dashboard(1.0);
    let mut s = Scratch::default();
    let mut s_gen = Scratch::default();
    let area = changed(&old, &new, size, &mut s);
    assert_eq!(area, changed_general(&old, &new, size, &mut s_gen), "fast/general parity");
    let Area::Rects(rects) = area else {
        panic!("disjoint >1024 triangle sparklines must stay partial, got {area:?}");
    };
    assert_eq!(rects.len(), 2, "expected 2 tight disjoint sparkline rects, got {rects:?}");
    assert_disjoint_valid_rects(&rects, size, "top+bottom sparklines");
    assert!(rects_cover(&rects, [40, 32, 1239, 86]), "top cluster not covered: {rects:?}");
    assert!(rects_cover(&rects, [40, 860, 1240, 930]), "bottom cluster not covered: {rects:?}");
    assert!(rects.iter().all(|&r| r[3] < 240 || r[1] > 760), "static middle must stay clean: {rects:?}");
    let total_area: u64 = rects.iter().map(|&r| area_u64(r)).sum();
    assert!(total_area * 4 < u64::from(size.0) * u64::from(size.1), "clustered area too large: {total_area}");
    let (classified, _, _) = classify_changed(&old, &new, size, GlyphAtlas::default(), 0, &mut s);
    assert_eq!(classified, Area::Rects(rects));

    // Pigeonhole > MANY add (zero HashMap allocation) also clusters disjoint top + bottom triangles.
    let mut added_only = build_sparkline_band(32.0, 600, 1.0, NO_CLIP);
    added_only.extend(build_sparkline_band(860.0, 600, 700.0, NO_CLIP));
    let mut s_pigeon = Scratch::default();
    let Area::Rects(add_rects) = changed(&[], &added_only, size, &mut s_pigeon) else {
        panic!("disjoint >MANY add must cluster");
    };
    assert_eq!(add_rects.len(), 2);
    assert_disjoint_valid_rects(&add_rects, size, "pigeonhole add");
    assert_eq!((s_pigeon.old.capacity(), s_pigeon.new.capacity(), s_pigeon.counts_capacity()), (0, 0, 0));

    // 2. Adversarial reorders:
    //    (a) Reordered AND >MANY changed bounds both old and new regions into 2 disjoint rects.
    let mut reordered_new = build_sparkline_band(860.0, 600, 9000.0, NO_CLIP);
    reordered_new.extend(build_sparkline_band(32.0, 600, 8000.0, NO_CLIP));
    let Area::Rects(reo_rects) = changed(&added_only, &reordered_new, size, &mut s) else {
        panic!("reordered + >MANY changed must stay bounded to 2 disjoint rects");
    };
    assert_eq!(reo_rects.len(), 2);
    assert_disjoint_valid_rects(&reo_rects, size, "reordered >MANY");
    //    (b) Pure reorder of disjoint dense top + bottom (>MOST union) clusters into 2 disjoint rects.
    let mut pure_swap = build_sparkline_band(860.0, 600, 700.0, NO_CLIP);
    pure_swap.extend(build_sparkline_band(32.0, 600, 1.0, NO_CLIP));
    let Area::Rects(swap_rects) = changed(&added_only, &pure_swap, size, &mut s) else {
        panic!("pure reorder of dense disjoint top + bottom must cluster into 2 disjoint rects");
    };
    assert_eq!(swap_rects.len(), 2);
    assert_disjoint_valid_rects(&swap_rects, size, "pure swap");

    // 3. Disappearing shapes & opposite-edge sliding shapes (bounds BOTH old and new records!).
    let Area::Rects(disappear_rects) = changed(&added_only, &[], size, &mut s) else {
        panic!("disappearing >MANY triangles must cluster old bounds");
    };
    assert_eq!(disappear_rects.len(), 2);
    assert_disjoint_valid_rects(&disappear_rects, size, "disappearing");
    assert!(rects_cover(&disappear_rects, [40, 32, 1239, 86]) && rects_cover(&disappear_rects, [40, 860, 1239, 914]));

    let top_edge = build_sparkline_band(4.0, 1100, 10.0, NO_CLIP);
    let bot_edge = build_sparkline_band(880.0, 1100, 2000.0, NO_CLIP);
    let Area::Rects(slide_rects) = changed(&top_edge, &bot_edge, size, &mut s) else {
        panic!("opposite-edge sliding shapes must cover both old and new edges");
    };
    assert_eq!(slide_rects.len(), 2);
    assert_disjoint_valid_rects(&slide_rects, size, "opposite-edge slide");
    assert!(rects_cover(&slide_rects, [40, 4, 1239, 114]) && rects_cover(&slide_rects, [40, 880, 1239, 990]));

    // 4. Fractional clips are conservatively rounded outward in both clusters without leaking outside.
    let clip_top = [45.25, 36.75, 420.6, 84.3];
    let clip_bot = [120.4, 862.2, 680.8, 910.7];
    let mut frac_old = build_sparkline_band(32.0, 600, 1.0, clip_top);
    frac_old.extend(build_sparkline_band(860.0, 600, 700.0, clip_bot));
    let mut frac_new = build_sparkline_band(32.0, 600, 3001.0, clip_top);
    frac_new.extend(build_sparkline_band(860.0, 600, 3700.0, clip_bot));
    let Area::Rects(frac_rects) = changed(&frac_old, &frac_new, size, &mut s) else {
        panic!("fractionally clipped sparklines must cluster");
    };
    assert_eq!(frac_rects.len(), 2);
    assert_disjoint_valid_rects(&frac_rects, size, "fractional clips");
    assert!(rects_cover(&frac_rects, [45, 36, 421, 85]), "top fractional clip missed: {frac_rects:?}");
    assert!(rects_cover(&frac_rects, [120, 862, 681, 911]), "bottom fractional clip missed: {frac_rects:?}");
    assert!(frac_rects[0][0] >= 44 && frac_rects[0][2] <= 422, "top clip leaked: {frac_rects:?}");
    assert!(frac_rects[1][0] >= 119 && frac_rects[1][2] <= 682, "bottom clip leaked: {frac_rects:?}");

    // 5. > 8 disjoint clusters (12 tiles in a 4x3 grid) merge down to <= RECTS non-overlapping rects
    //    covering every tile while staying well below MOST.
    let mut many_clusters_old = Vec::with_capacity(1200);
    let mut many_clusters_new = Vec::with_capacity(1200);
    let mut tile_boxes = Vec::with_capacity(12);
    for row in 0..3usize {
        for col in 0..4usize {
            let bx = 40.0 + col as f32 * 400.0;
            let by = 40.0 + row as f32 * 420.0;
            tile_boxes.push([bx as u32, by as u32, (bx + 80.0) as u32, (by + 40.0) as u32]);
            for k in 0..100usize {
                let x = bx + (k % 20) as f32 * 4.0;
                let y = by + (k / 20) as f32 * 8.0;
                many_clusters_old.push(mk_triangle(x, y, 3.0, 6.0, NO_CLIP, (row * 400 + col * 100 + k) as f32));
                many_clusters_new.push(mk_triangle(x, y, 3.0, 6.0, NO_CLIP, 5000.0 + (row * 400 + col * 100 + k) as f32));
            }
        }
    }
    let Area::Rects(merged_rects) = changed(&many_clusters_old, &many_clusters_new, size, &mut s) else {
        panic!(">8 sparse clusters should merge to <= RECTS partial rects");
    };
    assert_disjoint_valid_rects(&merged_rects, size, ">8 clusters");
    for &tb in &tile_boxes {
        assert!(rects_cover(&merged_rects, tb), "tile {tb:?} missed by merged rects {merged_rects:?}");
    }

    // 6. Huge/overflowing/NaN bounds, nested/open layers, BackdropBlur, Effect, and unknown kind fail closed.
    let mut with_huge = added_only.clone();
    with_huge.push(mk_rect(0.0, 0.0, 1e6, 1e6, 99.0));
    assert_eq!(classify_changed(&[], &with_huge, size, GlyphAtlas::default(), 0, &mut s).0, Area::All);

    let huge_overflow = mk_triangle(2.0e38, 2.0e38, 2.0e38, 2.0e38, NO_CLIP, 1.0);
    let nan_rect = mk_triangle(f32::NAN, 32.0, 8.0, 8.0, NO_CLIP, 1.0);
    let nan_clip = mk_triangle(40.0, 32.0, 8.0, 8.0, [0.0, f32::NAN, 100.0, 100.0], 1.0);
    let inf_rect = mk_triangle(f32::INFINITY, 32.0, 8.0, 8.0, NO_CLIP, 1.0);
    let backdrop = Instance {
        rect: [40.0, 32.0, 80.0, 40.0],
        params: [12.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let effect = Instance {
        rect: [40.0, 32.0, 80.0, 40.0],
        params: [1.0, KIND_EFFECT, 4.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let unknown_kind = Instance {
        rect: [40.0, 32.0, 80.0, 40.0],
        params: [0.0, 99.0, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    for hazard in [huge_overflow, nan_rect, nan_clip, inf_rect, backdrop, effect, unknown_kind] {
        let mut bad_new = added_only.clone();
        bad_new.push(hazard);
        assert_eq!(changed(&[], &bad_new, size, &mut s), Area::All, "hazard in new must fail closed");
        assert_eq!(changed(&bad_new, &[], size, &mut s), Area::All, "hazard in old must fail closed");
    }

    // Open enclosing in-place prefix layer wrapping disjoint >MANY clusters stays partial!
    let open_layer = Instance::begin_layer([0.0, 0.0, 1600.0, 1000.0], NO_CLIP, LayerSpec { opacity: 0.9, ..Default::default() });
    let enc_old = vec![open_layer, Instance::end_layer()];
    let mut enc_new = vec![open_layer];
    enc_new.extend_from_slice(&added_only);
    enc_new.push(Instance::end_layer());
    let Area::Rects(enc_rects) = classify_changed(&enc_old, &enc_new, size, GlyphAtlas::default(), 0, &mut s).0 else {
        panic!("in-place open enclosing prefix layer wrapping disjoint >MANY clusters must stay partial");
    };
    assert_eq!(enc_rects.len(), 2, "expected 2 disjoint clusters under prefix_clip: {enc_rects:?}");
    assert_disjoint_valid_rects(&enc_rects, size, "in-place enclosing prefix layer");
    assert!(rects_cover(&enc_rects, [40, 32, 1239, 86]) && rects_cover(&enc_rects, [40, 860, 1239, 914]));

    // Balanced in-place nested layer inside the changed interval stays partial!
    let mut nested = build_sparkline_band(32.0, 600, 1.0, NO_CLIP);
    nested.push(Instance::begin_layer([40.0, 400.0, 100.0, 60.0], NO_CLIP, LayerSpec { opacity: 0.8, ..Default::default() }));
    nested.push(mk_rect(50.0, 410.0, 40.0, 20.0, 1.0));
    nested.push(Instance::end_layer());
    nested.extend(build_sparkline_band(860.0, 600, 700.0, NO_CLIP));
    let Area::Rects(nested_rects) = classify_changed(&[], &nested, size, GlyphAtlas::default(), 0, &mut s).0 else {
        panic!("balanced in-place nested layer inside disjoint >MANY clusters must stay partial");
    };
    assert_eq!(nested_rects.len(), 3, "expected 3 disjoint rects (top, nested card, bottom): {nested_rects:?}");
    assert_disjoint_valid_rects(&nested_rects, size, "balanced in-place nested layer");
    assert!(rects_cover(&nested_rects, [40, 400, 140, 460]));

    let mut nested_blur = build_sparkline_band(32.0, 600, 1.0, NO_CLIP);
    nested_blur.push(Instance::begin_layer([40.0, 32.0, 100.0, 60.0], NO_CLIP, LayerSpec { blur: 4.0, ..Default::default() }));
    nested_blur.push(Instance::end_layer());
    nested_blur.extend(build_sparkline_band(860.0, 600, 700.0, NO_CLIP));
    assert_eq!(changed(&[], &nested_blur, size, &mut s), Area::All);
}

#[test]
fn dense_primitive_many_boundary_fullscreen_scroll_and_alternating_whole_partial() {
    let size = (1600u32, 1000u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let atlas = GlyphAtlas::default();
    let fade = [0.0; 2];
    let build_pair = |total: usize, tag_offset: f32| -> Vec<Instance> {
        let half = total / 2;
        let rest = total - half;
        let mut v = Vec::with_capacity(total);
        for i in 0..half {
            v.push(mk_triangle(
                40.0 + (i % 140) as f32 * 8.0,
                32.0 + ((i / 140) % 4) as f32 * 14.0,
                7.0,
                10.0,
                NO_CLIP,
                tag_offset + i as f32,
            ));
        }
        for i in 0..rest {
            v.push(mk_triangle(
                40.0 + (i % 140) as f32 * 8.0,
                860.0 + ((i / 140) % 4) as f32 * 14.0,
                7.0,
                10.0,
                NO_CLIP,
                tag_offset + 50_000.0 + i as f32,
            ));
        }
        v
    };

    // 1. Exact MANY boundary (1024) and MANY + 1 (1025) both produce 2 tight non-overlapping rects.
    let mut s = Scratch::default();
    for count in [MANY, MANY + 1] {
        let a = build_pair(count, 0.0);
        let b = build_pair(count, 100_000.0);
        let Area::Rects(rects) = changed(&a, &b, size, &mut s) else {
            panic!("count={count} disjoint clusters must stay partial");
        };
        assert_eq!(rects.len(), 2, "count={count}: expected 2 disjoint rects, got {rects:?}");
        assert_disjoint_valid_rects(&rects, size, "MANY boundary");
        let Area::Rects(delta_rects) = changed(&[], &a, size, &mut s) else {
            panic!("count={count} disjoint add must stay partial");
        };
        assert_eq!(delta_rects.len(), 2);
        assert_disjoint_valid_rects(&delta_rects, size, "MANY boundary delta");
    }

    // 2. Contiguous full-screen scroll (> MOST) escalates cleanly to Area::Many / Area::All.
    let build_fullscreen = |dy: f32| -> Vec<Instance> {
        (0..2000usize)
            .map(|i| {
                let x = (i % 50) as f32 * 32.0;
                let y = ((i / 50) as f32 * 25.0 + dy).rem_euclid(980.0);
                mk_triangle(x, y, 28.0, 22.0, NO_CLIP, dy * 10_000.0 + i as f32)
            })
            .collect()
    };
    let scroll_a = build_fullscreen(0.0);
    let scroll_b = build_fullscreen(16.0);
    assert_eq!(changed(&scroll_a, &scroll_b, size, &mut s), Area::Many);
    assert_eq!(classify_changed(&scroll_a, &scroll_b, size, atlas, 0, &mut s).0, Area::All);

    // Exceeding the work cap (> 32,768 total middle instances) delegates cleanly in O(1) to middle_union.
    let huge_a = build_pair(17_000, 0.0);
    let huge_b = build_pair(17_000, 100_000.0);
    assert_eq!(classify_changed(&huge_a, &huge_b, size, atlas, 0, &mut s).0, Area::All);

    // 3. Alternating whole and partial frames stay valid, disjoint, and never leak stale state.
    let frame_p1 = build_pair(MANY + 120, 1.0);
    let frame_p2 = build_pair(MANY + 120, 200_000.0);
    let frame_p3 = build_pair(MANY + 120, 400_000.0);
    let mut dmg = Damage::default();
    assert!(matches!(dmg.plan_with(None, &frame_p1, size, clear, 1, atlas, fade, true, false), Plan::All("no previous frame")));
    let check_part = |plan: Plan, label: &str| {
        let Plan::Part { draw, present } = plan else {
            panic!("{label}: expected Plan::Part, got {plan:?}");
        };
        assert_eq!(draw.len(), 2, "{label}: expected 2 rects, got {draw:?}");
        assert_eq!(present.len(), 2);
        let u_rects: Vec<[u32; 4]> = present.iter().map(|r| [r[0] as u32, r[1] as u32, r[2] as u32, r[3] as u32]).collect();
        assert_disjoint_valid_rects(&u_rects, size, label);
        for (d, p) in draw.iter().zip(&u_rects) {
            assert_eq!(*d, [p[0], p[1], p[2] - p[0], p[3] - p[1]], "{label}: draw/present mismatch");
        }
    };
    check_part(dmg.plan_with(Some(&frame_p1), &frame_p2, size, clear, 1, atlas, fade, true, false), "partial 1");
    assert_eq!(dmg.plan_with(Some(&frame_p2), &frame_p3, size, clear, 1, atlas, fade, true, true), Plan::All("whole frames"));
    check_part(dmg.plan_with(Some(&frame_p3), &frame_p1, size, clear, 1, atlas, fade, true, false), "partial after whole_frames");
    assert_eq!(dmg.plan_with(Some(&frame_p1), &frame_p2, size, clear, 1, atlas, fade, false, false), Plan::All("not in place"));
    check_part(dmg.plan_with(Some(&frame_p2), &frame_p3, size, clear, 1, atlas, fade, true, false), "partial after not-in-place");
    assert_eq!(dmg.plan_with(Some(&frame_p3), &scroll_a, size, clear, 1, atlas, fade, true, false), Plan::All("many changed"));
    assert_eq!(
        dmg.plan_with(Some(&scroll_a), &scroll_a, size, clear, 1, atlas, fade, true, false),
        Plan::Part { draw: vec![[0, 0, 1, 1]], present: vec![[0, 0, 1, 1]] },
    );
    check_part(dmg.plan_with(Some(&frame_p1), &frame_p2, size, clear, 1, atlas, fade, true, false), "partial after scroll");
}

#[test]
fn dense_disjoint_sparklines_partial_damage_is_bit_exact_against_cpu_painter() {
    let size = (320u32, 240u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let atlas = crate::text::Atlas::new();
    let images = crate::pixels::ImageAtlas::default();
    let glyph_atlas = GlyphAtlas::of(&atlas);
    let (frame_a, frame_b, frame_c) = build_parity_sparkline_frames();

    let paint_rgba = |insts: &[Instance]| -> Vec<u8> {
        let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
        cpu_boot::paint(&cpu_boot::Scene::new(insts, &atlas, &images, size, clear), &mut cpu_boot::Target::new(&mut buf, size.0, size.1), 1)
            .expect("paint");
        buf
    };
    let assert_bit_exact = |prev: &[Instance], next: &[Instance], present: &[[i32; 4]], label: &str| {
        assert_eq!(present.len(), 2, "{label}: expected 2 disjoint rects, got {present:?}");
        assert!(
            !(present[0][0] < present[1][2] && present[1][0] < present[0][2] && present[0][1] < present[1][3] && present[1][1] < present[0][3]),
            "{label}: overlapping present rects {present:?}",
        );
        let px_prev = paint_rgba(prev);
        let px_next = paint_rgba(next);
        let mut diff_px = 0usize;
        for y in 0..size.1 as i32 {
            for x in 0..size.0 as i32 {
                let off = ((y as u32 * size.0 + x as u32) * 4) as usize;
                if px_prev[off..off + 4] != px_next[off..off + 4] {
                    diff_px += 1;
                    assert!(
                        present.iter().any(|r| x >= r[0] && x < r[2] && y >= r[1] && y < r[3]),
                        "{label}: differing pixel ({x}, {y}) fell outside {present:?}",
                    );
                }
            }
        }
        assert!(diff_px > 0, "{label}: frames must differ in rendered pixels");
    };

    let mut dmg = Damage::default();
    assert!(matches!(dmg.plan_with(None, &frame_a, size, clear, 1, glyph_atlas, [0.0; 2], true, false), Plan::All(_)));
    let Plan::Part { draw: d_ab, present: p_ab } = dmg.plan_with(Some(&frame_a), &frame_b, size, clear, 1, glyph_atlas, [0.0; 2], true, false) else {
        panic!("expected partial plan for frame_a -> frame_b");
    };
    assert_eq!(d_ab.len(), 2);
    assert_bit_exact(&frame_a, &frame_b, &p_ab, "frame_a -> frame_b");

    let Plan::Part { draw: d_bc, present: p_bc } = dmg.plan_with(Some(&frame_b), &frame_c, size, clear, 1, glyph_atlas, [0.0; 2], true, false) else {
        panic!("expected partial plan for disappearing top + shifted bottom");
    };
    assert_eq!(d_bc.len(), 2);
    assert_bit_exact(&frame_b, &frame_c, &p_bc, "frame_b -> frame_c");

    #[cfg(not(target_arch = "wasm32"))]
    {
        let input = PresentInput { size, swap: 1, fade_stops: [0.0; 2], atlas: glyph_atlas, instances_only: true };
        let mut present = PresentDamage::default();
        assert!(present.plan_and_commit_with(&frame_a, input, false).is_none());
        assert_eq!(present.plan_and_commit_with(&frame_b, input, false), Some(p_ab.clone()));
        assert_eq!(present.plan_and_commit_with(&frame_c, input, false), Some(p_bc));
        // Alternating whole/partial resets baseline once then resumes 2-rect partial present.
        assert!(present.plan_and_commit_with(&frame_a, input, true).is_none());
        assert!(present.plan_and_commit_with(&frame_a, input, false).is_none());
        assert_eq!(present.plan_and_commit_with(&frame_b, input, false), Some(p_ab));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn dense_disjoint_sparklines_retained_kept_partial_matches_fresh_whole_draw() {
    use crate::render::{Gpu, KeptDraw, OFFSCREEN_FORMAT, Renderer};

    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (320u32, 240u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let (frame_a, frame_b, frame_c) = build_parity_sparkline_frames();

    let make_target = || {
        let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("dense-clusters-partial-target"),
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
        (tex, view)
    };

    let render_fresh = |insts: &[Instance]| -> Vec<u8> {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let mut atlas = crate::text::Atlas::new();
        let (tex, view) = make_target();
        let readback = rune_staging::Readback::new(&gpu.device, "dense-clusters-fresh-rb", size.0, size.1, 4);
        renderer.set_fade_stops([0.0; 2]);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, insts, size);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw_timed(&mut enc, &view, clear, None);
        readback.copy_from(&mut enc, &tex);
        renderer.submit(&gpu.queue, enc);
        readback.read(&gpu.device)
    };

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::Atlas::new();
    let mut damage = Damage::default();
    let (tex, view) = make_target();
    let readback = rune_staging::Readback::new(&gpu.device, "dense-clusters-partial-rb", size.0, size.1, 4);
    let mut paint = 0u64;

    let mut step = |insts: &[Instance], expect_part: bool| -> (Vec<u8>, Result<KeptDraw, &'static str>) {
        paint += 1;
        renderer.set_fade_stops([0.0; 2]);
        let ga = GlyphAtlas::of(&atlas);
        let plan = damage.plan_with(renderer.last_instances(), insts, size, clear, 1, ga, [0.0; 2], true, false);
        renderer.next_instances(paint, None, insts);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, insts, size);
        if expect_part {
            let Plan::Part { draw, .. } = plan else {
                panic!("expected 2-rect Plan::Part for dense disjoint sparklines, got {plan:?}");
            };
            assert_eq!(draw.len(), 2, "expected 2 disjoint sparkline rects, got {draw:?}");
            renderer.arm_damage_culled(&gpu.device, &gpu.queue, insts, &draw, clear, size, OFFSCREEN_FORMAT, true);
        } else {
            assert!(matches!(plan, Plan::All(_)), "expected initial Plan::All, got {plan:?}");
        }
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &view, clear);
        let drawn = renderer.damage_drawn();
        readback.copy_from(&mut enc, &tex);
        renderer.submit(&gpu.queue, enc);
        (readback.read(&gpu.device), drawn)
    };

    // Frame 0: unarmed seed frame establishes `Damage` & `Renderer::last_instances()`.
    let (_, d0) = step(&frame_a, false);
    assert!(d0.is_err(), "unarmed seed frame reports not armed: {d0:?}");
    // Frame 1: 1st armed frame primes direct (`KeptDraw::Whole`).
    let (_, d1) = step(&frame_b, true);
    assert_eq!(d1, Ok(KeptDraw::Whole), "frame 1 primes direct");
    // Frame 2: 2nd armed frame allocates & catches up retained texture (`KeptDraw::Whole`).
    let (_, d2) = step(&frame_a, true);
    assert_eq!(d2, Ok(KeptDraw::Whole), "frame 2 allocates and catches up retained");

    // Frame 3: true primed retained `KeptDraw::Partial` across 2 disjoint dense chart clusters.
    let (partial_b, d3) = step(&frame_b, true);
    assert_eq!(d3, Ok(KeptDraw::Partial), "frame 3 must redraw via retained KeptDraw::Partial");
    let fresh_b = render_fresh(&frame_b);
    assert_eq!(partial_b, fresh_b, "retained KeptDraw::Partial frame_b must match fresh whole draw bit-for-bit");

    // Frame 4: true primed retained `KeptDraw::Partial` for disappearing top + shifted bottom.
    let (partial_c, d4) = step(&frame_c, true);
    assert_eq!(d4, Ok(KeptDraw::Partial), "frame 4 must redraw via retained KeptDraw::Partial");
    let fresh_c = render_fresh(&frame_c);
    assert_eq!(partial_c, fresh_c, "retained KeptDraw::Partial frame_c must match fresh whole draw bit-for-bit");
    assert_ne!(partial_b, partial_c, "frame_b and frame_c must differ in rendered pixels");
}

#[test]
fn inplace_glyph_atlas_overwrite_forces_whole_damage_and_present_over_disjoint_clusters() {
    let size = (320u32, 240u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let (mut frame_a, mut frame_b, _) = build_parity_sparkline_frames();
    // Insert a byte-identical static glyph sitting in the middle card between the top & bottom clusters.
    let mid_glyph = mk_glyph(120.0, 112.0, [4.0, 4.0, 16.0, 16.0]);
    frame_a.insert(2, mid_glyph);
    frame_b.insert(2, mid_glyph);

    let clean = GlyphAtlas { resets: 1, rasterized: 42, dirty_rows: false, pending_fills: false };
    let inplace_dirty = GlyphAtlas { dirty_rows: true, ..clean };
    let new_rasterized = GlyphAtlas { dirty_rows: true, rasterized: 43, ..clean };

    let mut dmg = Damage::default();
    assert!(matches!(dmg.plan_with(None, &frame_a, size, clear, 1, clean, [0.0; 2], true, false), Plan::All(_)));
    // Clean atlas stays partial (2 disjoint chart rects).
    let Plan::Part { draw, .. } = dmg.plan_with(Some(&frame_a), &frame_b, size, clear, 1, clean, [0.0; 2], true, false) else {
        panic!("clean atlas must keep 2-rect partial plan");
    };
    assert_eq!(draw.len(), 2);

    // In-place atlas row overwrite (`dirty_rows && rasterized == prev_rasterized`) while a
    // byte-identical middle glyph sits outside the 2 chart rects MUST force whole damage!
    assert_eq!(
        dmg.plan_with(Some(&frame_b), &frame_a, size, clear, 1, inplace_dirty, [0.0; 2], true, false),
        Plan::All("glyph atlas"),
        "in-place glyph atlas overwrite must force whole damage so middle glyph never keeps stale texels",
    );

    // Clean atlas resumes 2-rect partial damage cleanly.
    let Plan::Part { draw, .. } = dmg.plan_with(Some(&frame_a), &frame_b, size, clear, 1, clean, [0.0; 2], true, false) else {
        panic!("clean atlas after in-place overwrite must resume partial");
    };
    assert_eq!(draw.len(), 2);

    // Fresh rasterization (`rasterized != prev_rasterized`) allocates new slots and stays partial.
    let Plan::Part { draw, .. } = dmg.plan_with(Some(&frame_b), &frame_a, size, clear, 1, new_rasterized, [0.0; 2], true, false) else {
        panic!("new glyph rasterization without eviction should stay partial");
    };
    assert_eq!(draw.len(), 2);

    // Even with zero glyphs in the instance list, `dirty_rows && rasterized == prev_rasterized`
    // fails closed to whole damage.
    let (pure_a, pure_b, _) = build_parity_sparkline_frames();
    let mut pure_dmg = Damage::default();
    assert!(matches!(pure_dmg.plan_with(None, &pure_a, size, clear, 1, clean, [0.0; 2], true, false), Plan::All(_)));
    assert_eq!(
        pure_dmg.plan_with(Some(&pure_a), &pure_b, size, clear, 1, inplace_dirty, [0.0; 2], true, false),
        Plan::All("glyph atlas"),
    );

    #[cfg(not(target_arch = "wasm32"))]
    {
        let clean_in = PresentInput { size, swap: 1, fade_stops: [0.0; 2], atlas: clean, instances_only: true };
        let inplace_in = PresentInput { atlas: inplace_dirty, ..clean_in };
        let mut present = PresentDamage::default();
        assert!(present.plan_and_commit_with(&frame_a, clean_in, false).is_none());
        let part = present.plan_and_commit_with(&frame_b, clean_in, false).expect("clean atlas stays partial");
        assert_eq!(part.len(), 2);
        assert!(
            present.plan_and_commit_with(&frame_a, inplace_in, false).is_none(),
            "PresentDamage must fall back to whole present on in-place glyph atlas overwrite",
        );
        // Clean frame after whole present resumes 2-rect partial present.
        let resumed = present.plan_and_commit_with(&frame_b, clean_in, false).expect("clean atlas resumes partial");
        assert_eq!(resumed.len(), 2);
    }
}

#[test]
fn fade_stop_curve_change_forces_whole_damage_and_blocks_loop_patch() {
    let size = (320u32, 240u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let atlas = GlyphAtlas::default();
    let (mut frame_a, mut frame_b, _) = build_parity_sparkline_frames();
    // Static middle scroll-faded rect whose instance bytes stay unchanged while global fade_stops change.
    let mid_faded = Instance {
        rect: [40.0, 100.0, 240.0, 40.0],
        fill: [0.6, 0.7, 0.9, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: [40.0, 100.0, 280.0, 140.0],
        fade: [0x3c00_0000, 0x3c00_0000, 0, 0],
        ..Instance::zeroed()
    };
    frame_a.insert(2, mid_faded);
    frame_b.insert(2, mid_faded);

    let mut dmg = Damage::default();
    assert!(matches!(dmg.plan_with(None, &frame_a, size, clear, 1, atlas, [0.0, 0.0], true, false), Plan::All(_)));
    // Matching fade_stops (including signed-zero normalization `-0.0 == 0.0`) stays 2-rect partial.
    let Plan::Part { draw, .. } = dmg.plan_with(Some(&frame_a), &frame_b, size, clear, 1, atlas, [-0.0, 0.0], true, false) else {
        panic!("unchanged fade_stops must stay partial");
    };
    assert_eq!(draw.len(), 2);
    assert!(dmg.can_patch_loop_with(Some(&frame_b), &frame_a, &[3], size, clear, 1, atlas, [0.0, 0.0], false).is_ok());

    // Changing global fade_stops curve bits MUST block loop patching AND force whole damage!
    let next_stops = [0.25, 0.75];
    assert_eq!(
        dmg.can_patch_loop_with(Some(&frame_b), &frame_a, &[3], size, clear, 1, atlas, next_stops, false),
        Err("fade stops"),
        "changed fade_stops must decline loop patching",
    );
    assert_eq!(
        dmg.plan_with(Some(&frame_b), &frame_a, size, clear, 1, atlas, next_stops, true, false),
        Plan::All("fade stops"),
        "changed fade_stops must force whole damage so unchanged middle scroll-fade pixels update",
    );

    // Subsequent frame keeping `next_stops` resumes 2-rect partial damage cleanly.
    let Plan::Part { draw, .. } = dmg.plan_with(Some(&frame_a), &frame_b, size, clear, 1, atlas, next_stops, true, false) else {
        panic!("matching updated fade_stops must resume partial damage");
    };
    assert_eq!(draw.len(), 2);

    // Changing fade_stops with byte-identical instances also forces whole damage (not 1x1 keepalive).
    assert_eq!(
        dmg.plan_with(Some(&frame_b), &frame_b, size, clear, 1, atlas, [0.4, 0.9], true, false),
        Plan::All("fade stops"),
    );
}

#[test]
fn loop_patch_rejects_dirty_atlas_rows_with_changed_spinner_and_unpatched_glyph() {
    let size = (320u32, 240u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let fade = [0.0; 2];
    let clean = GlyphAtlas { resets: 1, rasterized: 42, dirty_rows: false, pending_fills: false };
    let inplace_dirty = GlyphAtlas { dirty_rows: true, ..clean };

    let spinner_a = mk_glyph(16.0, 16.0, [1.0, 1.0, 16.0, 16.0]);
    let spinner_b = mk_glyph(16.0, 16.0, [20.0, 1.0, 16.0, 16.0]);
    let static_glyph = mk_glyph(180.0, 120.0, [40.0, 1.0, 16.0, 16.0]);
    let frame_a = [spinner_a, static_glyph];
    let frame_b = [spinner_b, static_glyph];

    let mut dmg = Damage::default();
    assert!(matches!(dmg.plan_with(None, &frame_a, size, clear, 1, clean, fade, true, false), Plan::All(_)));
    // Clean atlas allows patching only the spinner slot.
    assert!(dmg.can_patch_loop_with(Some(&frame_a), &frame_b, &[0], size, clear, 1, clean, fade, false).is_ok());

    // Dirty atlas rows MUST be rejected by `can_patch_loop_with` even though patched slot 0 differs,
    // so `arm_loop` cannot bypass `plan_with` and leave unpatched slot 1 sampling stale texels.
    assert_eq!(
        dmg.can_patch_loop_with(Some(&frame_a), &frame_b, &[0], size, clear, 1, inplace_dirty, fade, false),
        Err("glyph atlas"),
        "dirty glyph atlas rows must decline loop patching and fall through to coverage-aware planning",
    );
    assert_eq!(
        dmg.plan_with(Some(&frame_a), &frame_b, size, clear, 1, inplace_dirty, fade, true, false),
        Plan::All("glyph atlas"),
        "fallthrough planner must force whole damage when an unpatched glyph sits outside the spinner rect",
    );

    // When the changed spinner is the only glyph, `can_patch_loop_with` still declines dirty rows
    // and the fallthrough planner keeps it partial because every visible glyph is covered.
    let lone_a = [spinner_a];
    let lone_b = [spinner_b];
    let mut lone_dmg = Damage::default();
    assert!(matches!(lone_dmg.plan_with(None, &lone_a, size, clear, 1, clean, fade, true, false), Plan::All(_)));
    assert_eq!(
        lone_dmg.can_patch_loop_with(Some(&lone_a), &lone_b, &[0], size, clear, 1, inplace_dirty, fade, false),
        Err("glyph atlas"),
    );
    assert!(matches!(
        lone_dmg.plan_with(Some(&lone_a), &lone_b, size, clear, 1, inplace_dirty, fade, true, false),
        Plan::Part { .. },
    ));
}

#[test]
fn layer_aware_clusters_perf_panel_and_timeline_under_prefix_clip_and_mixed_glyphs() {
    let size = (1600u32, 1000u32);
    let prefix_clip = [16.0, 16.0, 1584.0, 984.0];
    let outer_layer = Instance::begin_layer(
        [16.0, 16.0, 1568.0, 968.0],
        prefix_clip,
        LayerSpec { opacity: 0.96, clip_radius: 10.0, ..Default::default() },
    );
    let mut static_workspace = vec![Instance::begin_layer(
        [40.0, 140.0, 1520.0, 600.0], [40.0, 140.0, 1560.0, 740.0],
        LayerSpec { clip_radius: 8.0, ..Default::default() },
    )];
    static_workspace.extend((0..64usize).map(|i| {
        mk_rect(60.0 + (i % 16) as f32 * 90.0, 160.0 + (i / 16) as f32 * 140.0, 70.0, 100.0, 30.0 + i as f32)
    }));
    static_workspace.push(Instance::end_layer());
    let panel_clip = [80.0, 820.0, 1520.0, 976.0];
    let build_frame = |phase: f32, extra_tris: usize, panel_opacity: f32| -> Vec<Instance> {
        let mut out = Vec::with_capacity(1400);
        out.push(outer_layer);
        // Top-left timeline indicator (far from bottom PerfPanel).
        out.push(mk_rect(24.0 + phase * 4.0, 24.0, 96.0, 18.0, 0.3 + phase * 0.1));
        out.push(mk_glyph(32.0, 26.0, [phase, 0.0, 16.0, 16.0]));
        // Unchanged static workspace wrapped in a balanced in-place Kind::Layer.
        out.extend_from_slice(&static_workspace);
        // Bottom PerfPanel card wrapped in a balanced in-place rounded-clip Kind::Layer with
        // mixed Rect/Triangle/Segment (~420 geom) + ~720 Glyph readouts (glyphs > geom_count, total > MANY).
        out.push(Instance::begin_layer(
            [80.0, 820.0, 1440.0, 156.0],
            panel_clip,
            LayerSpec { opacity: panel_opacity, clip_radius: 8.0, ..Default::default() },
        ));
        for i in 0..(400 + extra_tris) {
            let x = 92.0 + (i % 100) as f32 * 14.0;
            let y = 832.0 + (i / 100) as f32 * 12.0;
            out.push(mk_triangle(x, y, 10.0, 10.0, panel_clip, 100.0 + phase * 500.0 + i as f32));
        }
        for k in 0..20usize {
            let y = 890.0 + (k % 5) as f32 * 10.0;
            out.push(mk_segment(92.0, y, 520.0 + k as f32 * 8.0, y + 2.0, 50.0 + phase + k as f32));
        }
        for i in 0..720usize {
            let x = 92.0 + (i % 90) as f32 * 15.0;
            let y = 892.0 + (i / 90) as f32 * 10.0;
            out.push(mk_glyph(x, y, [phase + i as f32, 0.0, 14.0, 14.0]));
        }
        out.push(Instance::end_layer());
        out.push(Instance::end_layer());
        out
    };

    let mut s = Scratch::default();
    let frame_a = build_frame(0.0, 0, 1.0);
    let frame_b = build_frame(1.0, 0, 1.0);
    let (area, why, _) = classify_changed(&frame_a, &frame_b, size, GlyphAtlas::default(), 0, &mut s);
    let Area::Rects(rects) = area else {
        panic!("4 Hz PerfPanel + timeline under prefix_clip must stay partial, got ({area:?}, {why:?})");
    };
    assert_eq!(rects.len(), 2, "expected 2 tight disjoint rects (timeline + PerfPanel), got {rects:?}");
    assert_disjoint_valid_rects(&rects, size, "PerfPanel + timeline same-len");
    assert!(rects_cover(&rects, [24, 24, 124, 42]), "timeline indicator missed: {rects:?}");
    assert!(rects_cover(&rects, [92, 832, 1488, 976]), "PerfPanel card missed: {rects:?}");
    assert!(rects.iter().all(|&r| r[3] < 120 || r[1] > 760), "static middle must stay clean: {rects:?}");
    let total_area: u64 = rects.iter().map(|&r| area_u64(r)).sum();
    assert!(total_area * 3 < u64::from(size.0) * u64::from(size.1), "clustered area too large: {total_area}");

    // Unequal-length PerfPanel update (sparkline count changed) inside prefix_clip + balanced layer
    // also clusters tightly without escalating to Area::Many.
    let mut panel_only_a = vec![outer_layer];
    panel_only_a.extend_from_slice(&static_workspace);
    let panel_start = panel_only_a.len();
    panel_only_a.extend_from_slice(&frame_a[panel_start + 2..]);
    let frame_c = build_frame(2.0, 12, 1.0);
    let mut panel_only_c = vec![outer_layer];
    panel_only_c.extend_from_slice(&static_workspace);
    panel_only_c.extend_from_slice(&frame_c[panel_start + 2..]);
    let (area_var, why_var, _) = classify_changed(&panel_only_a, &panel_only_c, size, GlyphAtlas::default(), 0, &mut s);
    let Area::Rects(var_rects) = area_var else {
        panic!("unequal-len PerfPanel update under prefix_clip must stay partial, got ({area_var:?}, {why_var:?})");
    };
    assert_disjoint_valid_rects(&var_rects, size, "PerfPanel unequal-len");
    assert!(var_rects.iter().all(|&r| r[1] >= 818), "dirty rects must stay inside PerfPanel: {var_rects:?}");

    // Changing a nested layer's own opacity in an equal-length middle slice MUST still cover
    // byte-identical children inside that layer (even outside the layer's nominal rect).
    let (mut op_a, mut op_b) = (build_frame(0.0, 0, 1.0), build_frame(1.0, 0, 1.0));
    let steady_child = mk_rect(1460.0, 400.0, 40.0, 20.0, 0.42);
    let at = op_a.len() - 1;
    let mk_op = |op| Instance::begin_layer([80.0, 820.0, 100.0, 40.0], NO_CLIP, LayerSpec { opacity: op, ..Default::default() });
    op_a.splice(at..at, [mk_op(0.8), steady_child, Instance::end_layer()]);
    op_b.splice(at..at, [mk_op(0.9), steady_child, Instance::end_layer()]);
    let Area::Rects(op_rects) = changed(&op_a, &op_b, size, &mut s) else {
        panic!("opacity-changing nested layer must remain partial while covering its children");
    };
    assert_disjoint_valid_rects(&op_rects, size, "opacity-changing nested layer");
    assert!(rects_cover(&op_rects, [1460, 400, 1500, 420]), "unchanged child inside changed layer missed: {op_rects:?}");

    // Tight prefix_clip clips overflowing > MANY changed primitives so dirty rects never leak past prefix_clip.
    let tight_clip = [100.0, 100.0, 360.0, 240.0];
    let tight_layer = Instance::begin_layer([100.0, 100.0, 260.0, 140.0], tight_clip, LayerSpec { opacity: 0.9, ..Default::default() });
    let mut clipped_old = vec![tight_layer];
    let mut clipped_new = vec![tight_layer];
    for i in 0..1_100usize {
        let x = 20.0 + (i % 150) as f32 * 10.0;
        let y = 20.0 + (i / 150) as f32 * 120.0;
        clipped_old.push(mk_triangle(x, y, 8.0, 8.0, NO_CLIP, i as f32));
        clipped_new.push(mk_triangle(x, y, 8.0, 8.0, NO_CLIP, 10_000.0 + i as f32));
    }
    clipped_old.push(Instance::end_layer());
    clipped_new.push(Instance::end_layer());
    let Area::Rects(clipped_rects) = changed(&clipped_old, &clipped_new, size, &mut s) else {
        panic!("prefix_clip-constrained dense change must stay partial");
    };
    assert_disjoint_valid_rects(&clipped_rects, size, "prefix_clip bounds");
    assert!(
        clipped_rects.iter().all(|&r| r[0] >= 99 && r[1] >= 99 && r[2] <= 361 && r[3] <= 241),
        "prefix_clip leaked outside [99..361, 99..241]: {clipped_rects:?}",
    );
}

#[test]
fn layer_aware_clusters_fail_closed_on_non_pointwise_and_unbalanced_layers() {
    let size = (1600u32, 1000u32);
    let band = |y_base: f32, tag_base: f32| -> Vec<Instance> {
        (0..600usize)
            .map(|i| mk_triangle(40.0 + (i % 150) as f32 * 8.0, y_base + (i / 150) as f32 * 14.0, 7.0, 12.0, NO_CLIP, tag_base + i as f32))
            .collect()
    };
    let mut disjoint_a = band(32.0, 1.0);
    disjoint_a.extend(band(860.0, 700.0));
    let mut disjoint_b = band(32.0, 5001.0);
    disjoint_b.extend(band(860.0, 5700.0));

    let blurred = Instance::begin_layer([0.0, 0.0, 1600.0, 1000.0], NO_CLIP, LayerSpec { blur: 4.0, ..Default::default() });
    let rotated = Instance::begin_layer([0.0, 0.0, 1600.0, 1000.0], NO_CLIP, LayerSpec::default()).turned(0.4, [800.0, 500.0]);
    let mut shaded = Instance::begin_layer([0.0, 0.0, 1600.0, 1000.0], NO_CLIP, LayerSpec::default());
    shaded.params[3] = crate::render::LAYER_SHADER_PARAM;

    let mut s = Scratch::default();
    for (label, bad_layer) in [("blur", blurred), ("rotate", rotated), ("shader", shaded)] {
        // 1. Open enclosing non-pointwise prefix layer -> Area::All.
        let mut p_old = vec![bad_layer];
        p_old.extend_from_slice(&disjoint_a);
        p_old.push(Instance::end_layer());
        let mut p_new = vec![bad_layer];
        p_new.extend_from_slice(&disjoint_b);
        p_new.push(Instance::end_layer());
        assert_eq!(changed(&p_old, &p_new, size, &mut s), Area::All, "prefix {label} layer must fail closed");

        // 2. Nested non-pointwise layer inside middle slice (equal-len AND unequal-len) -> Area::All.
        let mut m_old = band(32.0, 1.0);
        m_old.push(bad_layer);
        m_old.push(mk_rect(80.0, 420.0, 40.0, 20.0, 1.0));
        m_old.push(Instance::end_layer());
        m_old.extend(band(860.0, 700.0));
        let mut m_new = band(32.0, 5001.0);
        m_new.push(bad_layer);
        m_new.push(mk_rect(80.0, 420.0, 40.0, 20.0, 1.0));
        m_new.push(Instance::end_layer());
        m_new.extend(band(860.0, 5700.0));
        assert_eq!(changed(&m_old, &m_new, size, &mut s), Area::All, "nested equal-len {label} must fail closed");
        assert_eq!(changed(&[], &m_new, size, &mut s), Area::All, "nested unequal-len {label} must fail closed");
    }

    // 3. BackdropBlur inside a balanced in-place nested layer -> Area::All.
    let ok_layer = Instance::begin_layer([40.0, 400.0, 120.0, 80.0], NO_CLIP, LayerSpec { opacity: 0.9, ..Default::default() });
    let backdrop = Instance { rect: [50.0, 410.0, 80.0, 40.0], params: [12.0, KIND_BACKDROP_BLUR, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    let mut bd_old = band(32.0, 1.0);
    bd_old.extend([ok_layer, backdrop, Instance::end_layer()]);
    bd_old.extend(band(860.0, 700.0));
    let mut bd_new = band(32.0, 5001.0);
    bd_new.extend([ok_layer, backdrop, Instance::end_layer()]);
    bd_new.extend(band(860.0, 5700.0));
    assert_eq!(changed(&bd_old, &bd_new, size, &mut s), Area::All, "BackdropBlur inside nested layer must fail closed");

    // 4. Unbalanced LayerEnd closing prefix inside middle AND unclosed opening prefix layer -> Area::All.
    let prefix_ok = Instance::begin_layer([0.0, 0.0, 1600.0, 1000.0], NO_CLIP, LayerSpec { opacity: 0.9, ..Default::default() });
    let mut unbal_old = vec![prefix_ok];
    unbal_old.extend(band(32.0, 1.0));
    unbal_old.push(Instance::end_layer());
    unbal_old.extend(band(860.0, 700.0));
    let mut unbal_new = vec![prefix_ok];
    unbal_new.extend(band(32.0, 5001.0));
    unbal_new.push(Instance::end_layer());
    unbal_new.extend(band(860.0, 5700.0));
    assert_eq!(changed(&unbal_old, &unbal_new, size, &mut s), Area::All, "unbalanced LayerEnd closing prefix must fail closed");

    let mut unclosed_pre_old = vec![prefix_ok];
    unclosed_pre_old.extend_from_slice(&disjoint_a);
    let mut unclosed_pre_new = vec![prefix_ok];
    unclosed_pre_new.extend_from_slice(&disjoint_b);
    assert_eq!(changed(&unclosed_pre_old, &unclosed_pre_new, size, &mut s), Area::All, "unclosed prefix layer must fail closed");

    // 5. Mismatched middle open depth entering suffix & overflowing balanced depth (> 8) -> Area::All.
    let mut mis_old = vec![prefix_ok, ok_layer];
    mis_old.extend_from_slice(&disjoint_a);
    mis_old.extend([Instance::end_layer(), Instance::end_layer()]);
    let mut mis_new = vec![prefix_ok];
    mis_new.extend_from_slice(&disjoint_b);
    mis_new.extend([Instance::end_layer(), Instance::end_layer()]);
    assert_eq!(changed(&mis_old, &mis_new, size, &mut s), Area::All, "mismatched suffix layer depth must fail closed");

    let mut deep_old = band(32.0, 1.0);
    let mut deep_new = band(32.0, 5001.0);
    deep_old.extend(std::iter::repeat_n(ok_layer, 9));
    deep_new.extend(std::iter::repeat_n(ok_layer, 9));
    deep_old.push(mk_rect(50.0, 410.0, 30.0, 20.0, 1.0));
    deep_new.push(mk_rect(50.0, 410.0, 30.0, 20.0, 2.0));
    deep_old.extend(std::iter::repeat_n(Instance::end_layer(), 9));
    deep_new.extend(std::iter::repeat_n(Instance::end_layer(), 9));
    deep_old.extend(band(860.0, 700.0));
    deep_new.extend(band(860.0, 5700.0));
    assert_eq!(classify_changed(&deep_old, &deep_new, size, GlyphAtlas::default(), 0, &mut s).0, Area::All);
}
