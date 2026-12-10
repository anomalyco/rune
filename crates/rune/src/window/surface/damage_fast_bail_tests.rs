use bytemuck::Zeroable;

use super::*;
use crate::render::{KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_RECT, KIND_SEGMENT, KIND_TRIANGLE, LayerSpec, NO_CLIP};

fn mk_rect(x: f32, y: f32, w: f32, h: f32, tag: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [tag, 0.25, 0.5, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn mk_glyph(x: f32, y: f32, tag: f32) -> Instance {
    Instance {
        rect: [x, y, 6.0, 8.0],
        fill: [tag, 0.75, 1.0, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

#[test]
fn length_delta_gt_many_bails_without_hashing_for_add_and_remove() {
    let size = (1000u32, 1000u32);
    let header = mk_rect(10.0, 10.0, 100.0, 16.0, 0.1);
    let footer = mk_rect(10.0, 960.0, 100.0, 16.0, 0.2);

    // Localized card with MANY + 1 glyphs inside [40..280, 100..260] (<< MOST of 1000x1000).
    let mut big = Vec::with_capacity(MANY + 3);
    big.push(header);
    for i in 0..=MANY {
        big.push(mk_glyph(40.0 + (i % 32) as f32 * 7.0, 100.0 + (i / 32) as f32 * 10.0, i as f32));
    }
    big.push(footer);
    let small = vec![header, footer];

    let mut clip = Vec::new();
    let expected_add = middle_union(&small, &big, 1, 1, size, &mut clip, Area::Many);
    let expected_rem = middle_union(&big, &small, 1, 1, size, &mut clip, Area::Many);
    assert!(matches!(expected_add, Area::Rects(ref r) if r.len() == 1));
    assert_eq!(expected_add, expected_rem);

    // new.len() - old.len() == MANY + 1 > MANY -> zero hashing or map allocation.
    let mut s_add = Scratch::default();
    assert_eq!(changed(&small, &big, size, &mut s_add), expected_add);
    assert_eq!((s_add.old.capacity(), s_add.new.capacity(), s_add.counts_capacity()), (0, 0, 0));

    // old.len() - new.len() == MANY + 1 > MANY -> zero hashing or map allocation.
    let mut s_rem = Scratch::default();
    assert_eq!(changed(&big, &small, size, &mut s_rem), expected_rem);
    assert_eq!((s_rem.old.capacity(), s_rem.new.capacity(), s_rem.counts_capacity()), (0, 0, 0));

    // Spanning (> MOST) add and remove both bail directly to Area::Many ("many changed") with zero hashing.
    let wide: Vec<Instance> = (0..MANY + 20)
        .map(|i| mk_glyph((i % 2) as f32 * 980.0, (i as f32 * 3.2).min(980.0), i as f32))
        .collect();
    let mut s_wide = Scratch::default();
    let (out_add, why_add, _) = classify_changed(&[], &wide, size, GlyphAtlas::default(), 0, &mut s_wide);
    let (out_rem, why_rem, _) = classify_changed(&wide, &[], size, GlyphAtlas::default(), 0, &mut s_wide);
    assert_eq!((out_add, why_add), (Area::All, "many changed"));
    assert_eq!((out_rem, why_rem), (Area::All, "many changed"));
    assert_eq!((s_wide.old.capacity(), s_wide.new.capacity(), s_wide.counts_capacity()), (0, 0, 0));

    // Identical slices exit without touching hash scratch.
    let mut s_eq = Scratch::default();
    assert_eq!(changed(&big, &big, size, &mut s_eq), Area::Rects(Vec::new()));
    assert_eq!((s_eq.old.capacity(), s_eq.new.capacity(), s_eq.counts_capacity()), (0, 0, 0));
}

#[test]
fn complete_pane_swap_bails_early_and_matches_middle_union() {
    let size = (1200u32, 900u32);
    let n = 2000usize;

    // Localized disjoint 2000 -> 2000 swap (< MOST): matches middle_union and hashes only ~MANY + 1 per side.
    let old_local: Vec<Instance> = (0..n)
        .map(|i| mk_glyph(20.0 + (i % 40) as f32 * 7.0, 20.0 + (i / 40) as f32 * 9.0, i as f32))
        .collect();
    let new_local: Vec<Instance> = (0..n)
        .map(|i| mk_glyph(24.0 + (i % 40) as f32 * 7.0, 24.0 + (i / 40) as f32 * 9.0, (i + n) as f32))
        .collect();
    let mut clip = Vec::new();
    let expected = middle_union(&old_local, &new_local, 0, 0, size, &mut clip, Area::Many);
    assert!(matches!(expected, Area::Rects(ref r) if r.len() == 1));

    let mut s = Scratch::default();
    assert_eq!(changed(&old_local, &new_local, size, &mut s), expected);
    assert_eq!(s.old.len(), MANY + 1);
    assert_eq!(s.new.len(), MANY);
    assert_eq!(s.counts_len(), 2 * MANY + 1);

    // Window-spanning disjoint 2000 -> 2000 swap (> MOST): returns Area::Many after ~MANY + 1 hashes.
    let old_full: Vec<Instance> = (0..n)
        .map(|i| mk_glyph((i % 60) as f32 * 19.0, (i / 60) as f32 * 25.0, i as f32))
        .collect();
    let new_full: Vec<Instance> = (0..n)
        .map(|i| mk_glyph((i % 60) as f32 * 19.0 + 1.0, (i / 60) as f32 * 25.0 + 1.0, (i + n) as f32))
        .collect();
    assert_eq!(changed(&old_full, &new_full, size, &mut s), Area::Many);
    assert_eq!(s.old.len(), MANY + 1);
    assert_eq!(s.new.len(), MANY);

    // Interleaved identical chrome dividers inside the first `MANY` slots still bail early.
    let mut old_div = old_local.clone();
    let mut new_div = new_local.clone();
    for k in 0..5usize {
        let div = mk_rect(20.0, 30.0 + k as f32 * 40.0, 260.0, 1.0, 9999.0 + k as f32);
        old_div[k * 40 + 5] = div;
        new_div[k * 40 + 5] = div;
    }
    let expected_div = middle_union(&old_div, &new_div, 0, 0, size, &mut clip, Area::Many);
    assert_eq!(changed(&old_div, &new_div, size, &mut s), expected_div);
    assert!(s.old.len() <= MANY + 6, "expected early old bail, got {}", s.old.len());
    assert!(s.new.len() <= MANY + 5, "expected early new bail, got {}", s.new.len());

    // Conservation bound: abs_diff=200 <= MANY (max_added = MANY - 200) bails on the next miss.
    let old_400 = &old_local[..MANY + 200];
    let new_200 = &new_local[..MANY];
    let expected_400 = middle_union(old_400, new_200, 0, 0, size, &mut clip, Area::Many);
    assert_eq!(changed(old_400, new_200, size, &mut s), expected_400);
    assert_eq!(s.new.len(), MANY - 200);
    assert_eq!(s.old.len(), MANY + 1);

    // Unsafe layer past the early-bail index in a localized swap still falls back to Area::All.
    let mut old_unsafe = old_local.clone();
    old_unsafe[1500] = Instance::begin_layer([20.0, 20.0, 100.0, 100.0], NO_CLIP, LayerSpec { blur: 4.0, ..Default::default() });
    old_unsafe[1501] = Instance::end_layer();
    assert_eq!(changed(&old_unsafe, &new_local, size, &mut s), Area::All);
}

#[test]
fn small_shifted_insert_and_boundary_many_preserve_tight_damage() {
    let size = (1600u32, 1000u32);

    // 2000 untouched middle instances with 5 inserted at index 0 and 1 changed at the tail so
    // prefix/suffix trimming leaves the whole slice intact (start == 0, end == 0).
    let middle: Vec<Instance> = (0..2000usize)
        .map(|i| mk_glyph(400.0 + (i % 50) as f32 * 10.0, 100.0 + (i / 50) as f32 * 12.0, 100.0 + i as f32))
        .collect();
    let tail_old = mk_rect(1500.0, 900.0, 20.0, 20.0, 1.0);
    let tail_new = mk_rect(1500.0, 900.0, 20.0, 20.0, 2.0);
    let mut old = middle.clone();
    old.push(tail_old);
    let mut new: Vec<Instance> = (0..5usize)
        .map(|i| mk_rect(20.0 + i as f32 * 10.0, 20.0, 8.0, 8.0, 10.0 + i as f32))
        .collect();
    new.extend_from_slice(&middle);
    new.push(tail_new);

    let mut s = Scratch::default();
    let Area::Rects(rects) = changed(&old, &new, size, &mut s) else {
        panic!("expected tight Area::Rects for 5-item shifted insert");
    };
    assert_eq!(rects.len(), 2, "only inserted cluster and changed tail should be dirty: {rects:?}");
    let total_area: u64 = rects.iter().map(|&r| area_u64(r)).sum();
    assert!(total_area < 4000, "middle instances must not be damaged, area={total_area}, rects={rects:?}");

    // Exact boundary: MANY removed ((MANY - 1) front + tail_old) + MANY added (dup + (MANY - 2) front + tail_new),
    // with tail_old != tail_new so suffix trimming keeps middle[..100] and dup (at old_b[MANY + 99], past
    // the initial MANY + 1 window) inside the active slice.
    let dup = mk_rect(10.0, 950.0, 8.0, 8.0, 7777.0);
    let mut old_b: Vec<Instance> = (0..MANY - 1)
        .map(|i| mk_glyph(10.0 + (i % 16) as f32 * 6.0, 10.0 + (i / 16) as f32 * 6.0, 2000.0 + i as f32))
        .collect();
    old_b.extend_from_slice(&middle[..100]);
    old_b.push(dup);
    old_b.push(tail_old);
    let mut new_b = vec![dup];
    new_b.extend((0..MANY - 2).map(|i| mk_glyph(10.0 + (i % 16) as f32 * 6.0, 200.0 + (i / 16) as f32 * 6.0, 5000.0 + i as f32)));
    new_b.extend_from_slice(&middle[..100]);
    new_b.push(dup);
    new_b.push(tail_new);
    let Area::Rects(b_rects) = changed(&old_b, &new_b, size, &mut s) else {
        panic!("expected tight Area::Rects at exact MANY boundary with duplicate");
    };
    assert_eq!(s.old.len(), old_b.len(), "tail must not be trimmed or early-bailed");
    assert!(!b_rects.iter().any(|r| r[0] <= 400 && r[2] >= 890), "untouched middle span must remain excluded: {b_rects:?}");

    // Exact removed == MANY boundary with abs_diff == MANY - 1 (max_added == 1): (MANY - 1) removed at front + 1 tail edit.
    let mut old_r: Vec<Instance> = (0..MANY - 1)
        .map(|i| mk_glyph(10.0 + (i % 16) as f32 * 6.0, 10.0 + (i / 16) as f32 * 6.0, 8000.0 + i as f32))
        .collect();
    old_r.extend_from_slice(&middle[..100]);
    old_r.push(tail_old);
    let mut new_r = middle[..100].to_vec();
    new_r.push(tail_new);
    let Area::Rects(r_rects) = changed(&old_r, &new_r, size, &mut s) else {
        panic!("expected tight Area::Rects at exact removed == MANY boundary");
    };
    assert_eq!(r_rects.len(), 2, "expected removed cluster + tail only: {r_rects:?}");

    // Reordering 1 item across > MANY shared items spanning > MOST still returns Area::All ("reordered").
    let mover = mk_rect(0.0, 0.0, 10.0, 10.0, 42.0);
    let far = mk_rect(1580.0, 980.0, 10.0, 10.0, 43.0);
    let mut old_re = vec![mover];
    old_re.extend_from_slice(&middle[..MANY + 100]);
    old_re.push(far);
    let mut new_re = middle[..MANY + 100].to_vec();
    new_re.push(far);
    new_re.push(mover);
    let (out, why, _) = classify_changed(&old_re, &new_re, size, GlyphAtlas::default(), 0, &mut s);
    assert_eq!((out, why), (Area::All, "reordered"));
}

#[test]
fn scratch_capacity_shrinks_after_hysteresis_and_stays_steady() {
    let size = (1600u32, 1000u32);
    // Different lengths (one extra leading item in `new`) exercise the streaming multiset hash
    // path so this test validates hash-buffer shrink hysteresis independently of the same-length
    // fast path.
    let build_pair = |mid_len: usize| {
        let mut old = Vec::with_capacity(mid_len + 2);
        let mut new = Vec::with_capacity(mid_len + 3);
        old.push(mk_rect(10.0, 10.0, 10.0, 10.0, 1.0));
        new.push(mk_rect(10.0, 10.0, 10.0, 10.0, 2.0));
        new.push(mk_rect(10.0, 10.0, 10.0, 10.0, 2.5));
        for i in 0..mid_len {
            let inst = mk_glyph(100.0 + (i % 80) as f32 * 8.0, 100.0 + (i / 80) as f32 * 8.0, 10.0 + i as f32);
            old.push(inst);
            new.push(inst);
        }
        old.push(mk_rect(1500.0, 900.0, 10.0, 10.0, 3.0));
        new.push(mk_rect(1500.0, 900.0, 10.0, 10.0, 4.0));
        (old, new)
    };

    let (big_old, big_new) = build_pair(4096);
    let small_old = [mk_rect(10.0, 10.0, 10.0, 10.0, 1.0)];
    let small_new = [mk_rect(10.0, 10.0, 10.0, 10.0, 2.0)];

    let mut s = Scratch::default();
    assert!(matches!(changed(&big_old, &big_new, size, &mut s), Area::Rects(_)));
    let peak_counts = s.counts_capacity();
    let peak_old = s.old.capacity();
    let peak_new = s.new.capacity();
    assert!(peak_counts > SCRATCH_MIN_CAP && peak_old > SCRATCH_MIN_CAP && peak_new > SCRATCH_MIN_CAP);

    // SCRATCH_SHRINK_FRAMES - 1 small frames do not shrink yet.
    for _ in 0..SCRATCH_SHRINK_FRAMES - 1 {
        assert!(matches!(changed(&small_old, &small_new, size, &mut s), Area::Rects(_)));
    }
    assert_eq!(s.counts_capacity(), peak_counts);
    assert_eq!(s.old.capacity(), peak_old);

    // One large frame resets the consecutive small-frame counter.
    assert!(matches!(changed(&big_old, &big_new, size, &mut s), Area::Rects(_)));
    assert_eq!(s.small_frames, 0);
    for _ in 0..SCRATCH_SHRINK_FRAMES - 1 {
        assert!(matches!(changed(&small_old, &small_new, size, &mut s), Area::Rects(_)));
    }
    assert_eq!(s.counts_capacity(), peak_counts);

    // The SCRATCH_SHRINK_FRAMES-th consecutive small frame shrinks all sparse buffers.
    assert!(matches!(changed(&small_old, &small_new, size, &mut s), Area::Rects(_)));
    assert!(s.counts_capacity() <= SCRATCH_MIN_CAP, "counts cap: {}", s.counts_capacity());
    assert!(s.old.capacity() <= SCRATCH_MIN_CAP, "old cap: {}", s.old.capacity());
    assert!(s.new.capacity() <= SCRATCH_MIN_CAP, "new cap: {}", s.new.capacity());
    assert!(s.each.capacity() <= SCRATCH_MIN_CAP, "each cap: {}", s.each.capacity());
    assert_eq!(s.small_frames, 0);

    // Identical frames also advance hysteresis and clear stale counts before shrinking.
    assert!(matches!(changed(&big_old, &big_new, size, &mut s), Area::Rects(_)));
    assert!(s.counts_capacity() > SCRATCH_MIN_CAP);
    for _ in 0..SCRATCH_SHRINK_FRAMES {
        assert_eq!(changed(&small_old, &small_old, size, &mut s), Area::Rects(Vec::new()));
    }
    assert!(s.counts_capacity() <= SCRATCH_MIN_CAP);
    assert!(s.counts_is_empty());

    // Steady-state medium frames (~900 unique hashes) settle without thrashing shrink_to.
    let (huge_old, huge_new) = build_pair(8192);
    let (med_old, med_new) = build_pair(900);
    assert!(matches!(changed(&huge_old, &huge_new, size, &mut s), Area::Rects(_)));
    for _ in 0..SCRATCH_SHRINK_FRAMES {
        assert!(matches!(changed(&med_old, &med_new, size, &mut s), Area::Rects(_)));
    }
    let settled_cap = s.counts_capacity();
    assert!(settled_cap <= 904 * 4, "settled cap should fit within 4x steady usage: {settled_cap}");
    assert!(matches!(changed(&med_old, &med_new, size, &mut s), Area::Rects(_)));
    assert_eq!(s.small_frames, 0, "settled medium frames must not re-arm shrink hysteresis");
    assert_eq!(s.counts_capacity(), settled_cap);
}

#[test]
fn sliding_bottom_chart_with_distant_caret_produces_disjoint_partial_damage() {
    let size = (1600u32, 1000u32);
    // 540 stacked chart bars in a narrow bottom strip (~540 changed instances per side, > 256 and <= MANY)
    // paired with a distant 1 px blinking caret at the top-left of the window.
    let build = |shift: f32, caret_on: bool| -> Vec<Instance> {
        let mut v = Vec::with_capacity(700);
        if caret_on {
            v.push(mk_rect(80.0, 48.0, 1.0, 16.0, 0.99));
        } else {
            v.push(mk_rect(80.0, 48.0, 1.0, 16.0, 0.01));
        }
        // Untouched middle content spanning the window.
        for i in 0..120usize {
            v.push(mk_glyph(60.0 + (i % 20) as f32 * 40.0, 140.0 + (i / 20) as f32 * 90.0, 10.0 + i as f32));
        }
        // 540 changed chart bar segments in bottom strip y = [920..984].
        for i in 0..180usize {
            let x = 20.0 + i as f32 * 8.0;
            for seg in 0..3usize {
                let y = 920.0 + seg as f32 * 20.0;
                let h = 10.0 + ((i + seg) as f32 + shift) % 9.0;
                v.push(mk_rect(x, y, 6.0, h, 1000.0 + shift * 100.0 + seg as f32));
            }
        }
        v
    };
    let old = build(0.0, true);
    let new = build(1.0, false);
    let mut s = Scratch::default();
    let Area::Rects(rects) = changed(&old, &new, size, &mut s) else {
        panic!("expected tight disjoint partial damage, got full/many redraw");
    };
    assert_eq!(rects.len(), 2, "expected 1 caret rect + 1 bottom chart strip rect, got {rects:?}");
    let total_area: u64 = rects.iter().map(|&r| area_u64(r)).sum();
    let window_area = u64::from(size.0) * u64::from(size.1);
    assert!(
        total_area * 10 < window_area,
        "disjoint damage should stay well under 10% of window (got {total_area}/{window_area}, rects={rects:?})"
    );
    let (out, _, _) = classify_changed(&old, &new, size, GlyphAtlas::default(), 0, &mut s);
    assert!(matches!(out, Area::Rects(ref r) if r.len() == 2), "classify_changed must stay partial: {out:?}");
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
    //    (b) Pure reorder of identical top + bottom (>MOST union) fails closed to Area::All.
    let mut pure_swap = build_sparkline_band(860.0, 600, 700.0, NO_CLIP);
    pure_swap.extend(build_sparkline_band(32.0, 600, 1.0, NO_CLIP));
    assert_eq!(changed(&added_only, &pure_swap, size, &mut s), Area::All);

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

    // Open enclosing prefix layer wrapping disjoint >MANY clusters fails closed (>MOST union -> Area::All).
    let open_layer = Instance::begin_layer([0.0, 0.0, 1600.0, 1000.0], NO_CLIP, LayerSpec { opacity: 0.9, ..Default::default() });
    let enc_old = vec![open_layer, Instance::end_layer()];
    let mut enc_new = vec![open_layer];
    enc_new.extend_from_slice(&added_only);
    enc_new.push(Instance::end_layer());
    assert_eq!(classify_changed(&enc_old, &enc_new, size, GlyphAtlas::default(), 0, &mut s).0, Area::All);

    // Nested layer inside the changed interval delegates to middle_union -> Area::All (>MOST or blurred).
    let mut nested = build_sparkline_band(32.0, 600, 1.0, NO_CLIP);
    nested.push(Instance::begin_layer([40.0, 400.0, 100.0, 60.0], NO_CLIP, LayerSpec { opacity: 0.8, ..Default::default() }));
    nested.push(mk_rect(50.0, 410.0, 40.0, 20.0, 1.0));
    nested.push(Instance::end_layer());
    nested.extend(build_sparkline_band(860.0, 600, 700.0, NO_CLIP));
    assert_eq!(classify_changed(&[], &nested, size, GlyphAtlas::default(), 0, &mut s).0, Area::All);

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
    assert!(matches!(dmg.plan_with(None, &frame_p1, size, clear, 1, atlas, true, false), Plan::All("no previous frame")));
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
    check_part(dmg.plan_with(Some(&frame_p1), &frame_p2, size, clear, 1, atlas, true, false), "partial 1");
    assert_eq!(dmg.plan_with(Some(&frame_p2), &frame_p3, size, clear, 1, atlas, true, true), Plan::All("whole frames"));
    check_part(dmg.plan_with(Some(&frame_p3), &frame_p1, size, clear, 1, atlas, true, false), "partial after whole_frames");
    assert_eq!(dmg.plan_with(Some(&frame_p1), &frame_p2, size, clear, 1, atlas, false, false), Plan::All("not in place"));
    check_part(dmg.plan_with(Some(&frame_p2), &frame_p3, size, clear, 1, atlas, true, false), "partial after not-in-place");
    assert_eq!(dmg.plan_with(Some(&frame_p3), &scroll_a, size, clear, 1, atlas, true, false), Plan::All("many changed"));
    assert_eq!(
        dmg.plan_with(Some(&scroll_a), &scroll_a, size, clear, 1, atlas, true, false),
        Plan::Part { draw: vec![[0, 0, 1, 1]], present: vec![[0, 0, 1, 1]] },
    );
    check_part(dmg.plan_with(Some(&frame_p1), &frame_p2, size, clear, 1, atlas, true, false), "partial after scroll");
}
