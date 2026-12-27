use bytemuck::Zeroable;

use super::*;
use crate::render::{KIND_GLYPH, KIND_RECT, LayerSpec, NO_CLIP};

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

    // Localized disjoint 2000 -> 2000 swap (< MOST): equal-length Bloom fast-bail matches
    // middle_union without populating Scratch's hash vectors or counts map.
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
    assert_eq!((s.old.len(), s.new.len(), s.counts_len()), (0, 0, 0));

    // Window-spanning disjoint 2000 -> 2000 swap (> MOST): Bloom-bails directly to Area::Many.
    let old_full: Vec<Instance> = (0..n)
        .map(|i| mk_glyph((i % 60) as f32 * 19.0, (i / 60) as f32 * 25.0, i as f32))
        .collect();
    let new_full: Vec<Instance> = (0..n)
        .map(|i| mk_glyph((i % 60) as f32 * 19.0 + 1.0, (i / 60) as f32 * 25.0 + 1.0, (i + n) as f32))
        .collect();
    assert_eq!(changed(&old_full, &new_full, size, &mut s), Area::Many);
    assert_eq!((s.old.len(), s.new.len(), s.counts_len()), (0, 0, 0));

    // Unequal-length disjoint 1999 -> 2000 swap skips the equal-length Bloom path and exercises
    // the general streaming early bail (~MANY + 1 hashes per side).
    let expected_unequal = middle_union(&old_local[..n - 1], &new_local, 0, 0, size, &mut clip, Area::Many);
    let mut s_gen = Scratch::default();
    assert_eq!(changed(&old_local[..n - 1], &new_local, size, &mut s_gen), expected_unequal);
    assert_eq!(s_gen.old.len(), MANY + 1);
    assert_eq!(s_gen.new.len(), MANY);
    assert_eq!(s_gen.counts_len(), 2 * MANY + 1);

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
