use bytemuck::Zeroable;

use super::*;
use crate::pixels::DirtyAtlasRect;
use crate::render::{KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_IMAGE, KIND_RECT, LayerSpec, NO_CLIP};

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

fn assert_parity(old: &[Instance], new: &[Instance], size: (u32, u32), label: &str) -> (Area, Scratch) {
    let mut s_fast = Scratch::default();
    let mut s_gen = Scratch::default();
    let fast = changed(old, new, size, &mut s_fast);
    let general = changed_general(old, new, size, &mut s_gen);
    assert_eq!(fast, general, "{label}: same-length fast path must match general path byte-for-byte");
    (fast, s_fast)
}

#[test]
fn distant_twin_animations_skip_hash_map_and_match_general_path() {
    let size = (1600u32, 1000u32);
    let n = 4096usize;
    let mut old: Vec<Instance> = (0..n)
        .map(|i| mk_glyph(120.0 + (i % 80) as f32 * 8.0, 80.0 + (i / 80) as f32 * 10.0, 100.0 + i as f32))
        .collect();
    let mut new = old.clone();
    // Sidebar spinner near index 40 + composer caret near the tail: trimmed span covers ~98% of N.
    old[40] = mk_rect(20.0, 60.0, 14.0, 14.0, 1.0);
    new[40] = mk_rect(20.0, 60.0, 14.0, 14.0, 2.0);
    old[n - 20] = mk_rect(1420.0, 920.0, 2.0, 18.0, 3.0);
    new[n - 20] = mk_rect(1420.0, 920.0, 2.0, 18.0, 4.0);

    let (area, s) = assert_parity(&old, &new, size, "distant twin animations");
    assert!(matches!(area, Area::Rects(ref r) if r.len() == 2), "expected 2 tight rects, got {area:?}");
    assert_eq!(
        (s.counts_capacity(), s.old.capacity(), s.new.capacity()),
        (0, 0, 0),
        "same-length fast path must not allocate HashMap or hash vecs"
    );
}

#[test]
fn medium_same_len_edits_and_duplicates_match_general_path_without_hashmap() {
    let size = (1600u32, 1000u32);
    let mut old: Vec<Instance> = (0..1200usize)
        .map(|i| mk_glyph(60.0 + (i % 50) as f32 * 8.0, 120.0 + (i / 50) as f32 * 10.0, i as f32))
        .collect();
    old[2] = mk_rect(16.0, 20.0, 10.0, 14.0, 9000.0);
    for k in 0..320usize {
        let idx = 800 + k;
        old[idx] = mk_rect(20.0 + (k % 80) as f32 * 10.0, 880.0 + (k / 80) as f32 * 14.0, 6.0, 10.0, 4000.0 + k as f32);
    }
    let mut new = old.clone();

    // 1. Medium in-place edit (> 16 and > 256 rects -> exercises sort-merge + cluster_many) with 0 HashMap allocs:
    //    caret at top-left + 320 bars in the bottom strip produce 2 disjoint clustered rects.
    new[2] = mk_rect(16.0, 20.0, 10.0, 14.0, 9001.0);
    for k in 0..320usize {
        let idx = 800 + k;
        new[idx] = mk_rect(20.0 + (k % 80) as f32 * 10.0, 880.0 + (k / 80) as f32 * 14.0, 6.0, 11.0, 5000.0 + k as f32);
    }
    let (area, s) = assert_parity(&old, &new, size, "medium chart + caret");
    assert!(matches!(area, Area::Rects(ref r) if r.len() == 2), "expected 2 clustered rects, got {area:?}");
    assert_eq!((s.counts_capacity(), s.old.capacity(), s.new.capacity()), (0, 0, 0));

    // Moving 320 glyphs from the middle viewport to the bottom alongside the top-left caret produces
    // 3 disjoint regions (caret + old middle location + new bottom location) matching general path.
    let mut moved = old.clone();
    moved[2] = mk_rect(16.0, 20.0, 10.0, 14.0, 9002.0);
    for k in 0..320usize {
        let idx = 400 + k;
        moved[idx] = mk_rect(860.0 + (k % 40) as f32 * 10.0, 860.0 + (k / 40) as f32 * 12.0, 6.0, 9.0, 6000.0 + k as f32);
    }
    let (area_moved, s_moved) = assert_parity(&old, &moved, size, "medium relocate + caret");
    assert!(matches!(area_moved, Area::Rects(ref r) if r.len() == 3), "expected 3 clustered rects, got {area_moved:?}");
    assert_eq!((s_moved.counts_capacity(), s_moved.old.capacity(), s_moved.new.capacity()), (0, 0, 0));

    // 2. Partial cancellation (`counts[dup] = +2 - 1 = +1 != 0`) stays on fast path and matches general path.
    let dup = mk_rect(100.0, 100.0, 16.0, 16.0, 42.0);
    let mut p_old = vec![dup, dup, mk_glyph(400.0, 400.0, 1.0), mk_rect(800.0, 500.0, 12.0, 12.0, 2.0)];
    let mut p_new = vec![
        mk_rect(100.0, 100.0, 16.0, 16.0, 77.0),
        mk_rect(140.0, 100.0, 16.0, 16.0, 78.0),
        mk_glyph(400.0, 400.0, 1.0),
        dup,
    ];
    let (_, s_partial) = assert_parity(&p_old, &p_new, size, "partial cancellation small");
    assert_eq!(s_partial.counts_capacity(), 0);

    // 3. Duplicate cancellation in the >16 sort-merge branch.
    for k in 0..20usize {
        p_old.push(mk_rect(200.0 + k as f32 * 12.0, 200.0, 8.0, 8.0, 300.0 + k as f32));
        p_new.push(mk_rect(200.0 + k as f32 * 12.0, 200.0, 8.0, 8.0, 600.0 + k as f32));
    }
    let (_, s_partial_med) = assert_parity(&p_old, &p_new, size, "partial cancellation medium");
    assert_eq!(s_partial_med.counts_capacity(), 0);
}

#[test]
fn swaps_and_reorders_fall_back_with_exact_parity() {
    let size = (400u32, 300u32);
    let a = mk_rect(20.0, 20.0, 20.0, 20.0, 1.0);
    let b = mk_rect(60.0, 20.0, 20.0, 20.0, 2.0);
    let mid = mk_glyph(180.0, 140.0, 3.0);

    // Adjacent localized swap -> single middle_union rect.
    assert_parity(&[a, b], &[b, a], size, "adjacent swap");
    // Swap separated by unchanged middle item.
    assert_parity(&[a, mid, b], &[b, mid, a], size, "separated swap");
    // Move one unchanged instance across a middle item (`[X, A, Y] -> [Z, A, X]`).
    let y = mk_rect(300.0, 240.0, 20.0, 20.0, 4.0);
    let z = mk_rect(320.0, 240.0, 20.0, 20.0, 5.0);
    assert_parity(&[a, mid, y], &[z, mid, a], size, "move across unchanged middle");

    // Wide corner swap spanning > MOST -> Area::All.
    let tl = mk_rect(0.0, 0.0, 20.0, 20.0, 10.0);
    let br = mk_rect(380.0, 280.0, 20.0, 20.0, 11.0);
    let (wide, _) = assert_parity(&[tl, mid, br], &[br, mid, tl], size, "wide corner swap");
    assert_eq!(wide, Area::All);
}

#[test]
fn layer_scopes_backdrop_blur_and_effects_preserve_exact_parity() {
    let size = (600u32, 400u32);
    let layer_a = Instance::begin_layer([40.0, 40.0, 120.0, 80.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() });
    let layer_b = Instance::begin_layer([40.0, 40.0, 120.0, 80.0], NO_CLIP, LayerSpec { opacity: 0.7, ..Default::default() });
    let inner_1 = mk_rect(50.0, 50.0, 30.0, 20.0, 1.0);
    let inner_2 = mk_rect(50.0, 50.0, 30.0, 20.0, 2.0);
    let tail_1 = mk_rect(520.0, 340.0, 20.0, 20.0, 3.0);
    let tail_2 = mk_rect(520.0, 340.0, 20.0, 20.0, 4.0);

    // 1. Unchanged Kind::Layer scope in the middle while a child inside it and a distant tail edit:
    //    stays on the zero-HashMap fast path and matches the general path identically.
    let old_in_layer = [layer_a, inner_1, Instance::end_layer(), mk_glyph(260.0, 180.0, 9.0), tail_1];
    let new_in_layer = [layer_a, inner_2, Instance::end_layer(), mk_glyph(260.0, 180.0, 9.0), tail_2];
    let (_, s_unchanged_layer) = assert_parity(&old_in_layer, &new_in_layer, size, "edit inside unchanged layer");
    assert_eq!(s_unchanged_layer.counts_capacity(), 0);

    // 2. Changed Kind::Layer marker alongside a distant tail edit: delegates to general path for
    //    exact scope expansion and layer-stack parity.
    let old_ch_layer = [layer_a, inner_1, Instance::end_layer(), tail_1];
    let new_ch_layer = [layer_b, inner_1, Instance::end_layer(), tail_2];
    assert_parity(&old_ch_layer, &new_ch_layer, size, "changed layer opacity + tail");

    // 3. Unclosed changed layer falls back to Area::All.
    let (unclosed, _) = assert_parity(&[layer_a, inner_1], &[layer_b, inner_1], size, "unclosed changed layer");
    assert_eq!(unclosed, Area::All);

    // 4. BackdropBlur and Effect: both in-place edit and swap match general path.
    let blur_a = Instance {
        rect: [10.0, 10.0, 60.0, 40.0],
        params: [0.0, KIND_BACKDROP_BLUR, 8.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let blur_b = Instance {
        rect: [10.0, 10.0, 60.0, 40.0],
        params: [0.0, KIND_BACKDROP_BLUR, 12.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let effect_a = Instance {
        rect: [120.0, 10.0, 50.0, 40.0],
        params: [1.0, KIND_EFFECT, 4.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    assert_parity(&[blur_a, inner_1, tail_1], &[blur_b, inner_1, tail_2], size, "backdrop blur in-place edit");
    let (blur_swap, _) = assert_parity(&[blur_a, tail_1], &[tail_1, blur_a], size, "backdrop blur swap");
    assert_eq!(blur_swap, Area::All);
    let (eff_swap, _) = assert_parity(&[effect_a, tail_1], &[tail_1, effect_a], size, "effect swap");
    assert_eq!(eff_swap, Area::All);
}

#[test]
fn plan_with_images_combines_same_len_fast_diff_with_dirty_image_rects() {
    let size = (800u32, 600u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let atlas = GlyphAtlas::default();
    let img = Instance {
        rect: [300.0, 200.0, 100.0, 80.0],
        params: [0.0, KIND_IMAGE, 0.0, 1.0],
        uv: [0.0, 0.0, 100.0, 80.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let mut prev = vec![mk_rect(10.0, 10.0, 12.0, 12.0, 1.0), img];
    for i in 0..200usize {
        prev.push(mk_glyph(40.0 + (i % 40) as f32 * 8.0, 40.0 + (i / 40) as f32 * 10.0, i as f32));
    }
    prev.push(mk_rect(760.0, 560.0, 10.0, 14.0, 2.0));

    let mut next = prev.clone();
    next[0] = mk_rect(10.0, 10.0, 12.0, 12.0, 3.0);
    *next.last_mut().unwrap() = mk_rect(760.0, 560.0, 10.0, 14.0, 4.0);

    let dirty = [DirtyAtlasRect {
        page: 0,
        slot: [0, 0, 100, 80],
        rect: [10, 10, 30, 30],
    }];

    let mut dmg = Damage::default();
    assert!(matches!(dmg.plan_with_images_and_whole(None, &prev, size, clear, 1, atlas, [0.0; 2], true, false, &[]).plan, Plan::All(_)));
    let planned = dmg.plan_with_images_and_whole(Some(&prev), &next, size, clear, 1, atlas, [0.0; 2], true, false, &dirty);
    assert_eq!(planned.first_dirty_image, Some(1));
    let Plan::Part { draw, .. } = planned.plan else { panic!("expected partial plan with dirty image") };
    assert_eq!(draw.len(), 3, "expected top-left edit + dirty image sub-rect + bottom-right edit: {draw:?}");
    assert_eq!(dmg.scratch.counts_capacity(), 0, "same-length fast path must keep HashMap unallocated");
}

#[test]
fn fast_block_trim_and_skip_prefix_match_reference_across_alignments_and_lengths() {
    fn ref_trim(old: &[Instance], new: &[Instance]) -> (usize, usize) {
        fn b(i: &Instance) -> &[u8] { bytemuck::bytes_of(i) }
        let start = old.iter().zip(new).take_while(|(x, y)| b(x) == b(y)).count();
        let end = old[start..]
            .iter()
            .rev()
            .zip(new[start..].iter().rev())
            .take_while(|(x, y)| b(x) == b(y))
            .count();
        (start, end)
    }

    let size = (1600u32, 1000u32);
    let base: Vec<Instance> = (0..320usize)
        .map(|i| mk_glyph(40.0 + (i % 64) as f32 * 8.0, 40.0 + (i / 64) as f32 * 12.0, i as f32))
        .collect();

    // 1. Empty and identical slices across block boundaries.
    for &len in &[0usize, 1, 63, 64, 65, 127, 128, 129, 320] {
        let s = &base[..len];
        for &skip in &[0usize, len / 2, len, len + 10] {
            assert_eq!(
                trim::trim_common_edges(s, s, skip),
                ref_trim(s, s),
                "identical len={len} skip={skip}"
            );
        }
        assert_eq!(trim::trim_common_edges(s, &[], 0), (0, 0));
        assert_eq!(trim::trim_common_edges(&[], s, 0), (0, 0));
    }

    // 2. Single-point edits and length changes around FAST_BLOCK (64) boundaries on both edges.
    for &pos in &[0usize, 1, 62, 63, 64, 65, 127, 128, 129, 191, 192, 255, 256, 319] {
        let mut edited = base.clone();
        edited[pos] = mk_rect(10.0, 10.0, 14.0, 14.0, 999.0 + pos as f32);
        let expected = ref_trim(&base, &edited);
        for &skip in &[0usize, pos.saturating_sub(65), pos.saturating_sub(1), pos] {
            assert_eq!(
                trim::trim_common_edges(&base, &edited, skip),
                expected,
                "same-len edit pos={pos} skip={skip}"
            );
        }

        // Insert 7 instances at `pos` (long common prefix AND long common suffix > FAST_BLOCK).
        let mut inserted = Vec::with_capacity(base.len() + 7);
        inserted.extend_from_slice(&base[..pos]);
        for k in 0..7usize {
            inserted.push(mk_rect(800.0 + k as f32 * 10.0, 800.0, 8.0, 8.0, 5000.0 + k as f32));
        }
        inserted.extend_from_slice(&base[pos..]);
        let exp_ins = ref_trim(&base, &inserted);
        for &skip in &[0usize, pos.saturating_sub(64), pos] {
            assert_eq!(
                trim::trim_common_edges(&base, &inserted, skip),
                exp_ins,
                "insert at pos={pos} skip={skip}"
            );
        }

        // Delete up to 7 instances at `pos`.
        let del_end = (pos + 7).min(base.len());
        let mut deleted = Vec::with_capacity(base.len());
        deleted.extend_from_slice(&base[..pos]);
        deleted.extend_from_slice(&base[del_end..]);
        let exp_del = ref_trim(&base, &deleted);
        for &skip in &[0usize, pos.saturating_sub(64), pos] {
            assert_eq!(
                trim::trim_common_edges(&base, &deleted, skip),
                exp_del,
                "delete at pos={pos} skip={skip}"
            );
        }
    }

    // 3. Streaming tail append, tail shrink, and mid-tail edit with certified `skip_prefix`
    //    produce byte-identical `Area` to `changed` (`skip_prefix = 0`) and `changed_general`.
    let mut appended = base.clone();
    for k in 0..12usize {
        appended.push(mk_glyph(100.0 + k as f32 * 8.0, 500.0, 8000.0 + k as f32));
    }
    for &skip in &[0usize, 63, 64, 192, base.len()] {
        let mut s_p = Scratch::default();
        let mut s_0 = Scratch::default();
        let mut s_g = Scratch::default();
        let a_p = changed_with_prefix(&base, &appended, size, &mut s_p, skip);
        let a_0 = changed(&base, &appended, size, &mut s_0);
        let a_g = changed_general(&base, &appended, size, &mut s_g);
        assert_eq!(a_p, a_0, "append skip={skip} must match skip=0");
        assert_eq!(a_p, a_g, "append skip={skip} must match general");
    }

    let shrunk = &base[..200];
    for &skip in &[0usize, 64, 128, 200] {
        let mut s_p = Scratch::default();
        let mut s_0 = Scratch::default();
        let a_p = changed_with_prefix(&base, shrunk, size, &mut s_p, skip);
        let a_0 = changed(&base, shrunk, size, &mut s_0);
        assert_eq!(a_p, a_0, "shrink skip={skip} must match skip=0");
    }

    // Overlapping repeated instances `[A, A, A]` vs `[A, A, A, A]`.
    let dup = mk_rect(20.0, 20.0, 10.0, 10.0, 7.0);
    let rep_old = vec![dup; 130];
    let rep_new = vec![dup; 135];
    assert_eq!(
        trim::trim_common_edges(&rep_old, &rep_new, 64),
        ref_trim(&rep_old, &rep_new),
        "overlapping repeated instances"
    );
}

#[test]
fn plan_with_images_inline_matches_vec_plan_across_unchanged_partial_and_many() {
    let size = (1280u32, 720u32);
    let clear = [0.1, 0.1, 0.1, 1.0];
    let atlas = GlyphAtlas::default();
    let base: Vec<Instance> = (0..512)
        .map(|i| mk_rect((i % 32) as f32 * 36.0 + 4.0, (i / 32) as f32 * 40.0 + 4.0, 12.0, 12.0, i as f32))
        .collect();

    let mut dmg_inline = Damage::default();
    let mut dmg_vec = Damage::default();
    assert_eq!(
        dmg_inline.plan_with_images_and_whole_prefix_inline(None, &base, size, clear, 1, atlas, [0.0; 2], true, false, &[], 0).plan.into_plan(),
        dmg_vec.plan_with_images_and_whole_prefix(None, &base, size, clear, 1, atlas, [0.0; 2], true, false, &[], 0).plan,
    );

    // Unchanged frame emits single [0, 0, 1, 1] inline rect matching Plan::Part.
    let same_inline = dmg_inline.plan_with_images_and_whole_prefix_inline(Some(&base), &base, size, clear, 1, atlas, [0.0; 2], true, false, &[], 0);
    let same_vec = dmg_vec.plan_with_images_and_whole_prefix(Some(&base), &base, size, clear, 1, atlas, [0.0; 2], true, false, &[], 0);
    assert_eq!(same_inline.plan.into_plan(), same_vec.plan);
    assert_eq!(same_inline.first_dirty_image, same_vec.first_dirty_image);

    // Two disjoint edits stay inline partial with exact parity.
    let mut moved = base.clone();
    moved[3] = mk_rect(112.0, 4.0, 12.0, 12.0, 9001.0);
    moved[400] = mk_rect(580.0, 484.0, 12.0, 12.0, 9002.0);
    let part_inline = dmg_inline.plan_with_images_and_whole_prefix_inline(Some(&base), &moved, size, clear, 1, atlas, [0.0; 2], true, false, &[], 0);
    let part_vec = dmg_vec.plan_with_images_and_whole_prefix(Some(&base), &moved, size, clear, 1, atlas, [0.0; 2], true, false, &[], 0);
    assert_eq!(part_inline.plan.into_plan(), part_vec.plan);

    // >256 changed rects exercises cluster_many_inline with exact parity.
    let mut many = base.clone();
    for (i, slot) in many[..300].iter_mut().enumerate() {
        *slot = mk_rect((i % 32) as f32 * 36.0 + 4.0, (i / 32) as f32 * 40.0 + 4.0, 12.0, 12.0, 5000.0 + i as f32);
    }
    let many_inline = dmg_inline.plan_with_images_and_whole_prefix_inline(Some(&moved), &many, size, clear, 1, atlas, [0.0; 2], true, false, &[], 0);
    let many_vec = dmg_vec.plan_with_images_and_whole_prefix(Some(&moved), &many, size, clear, 1, atlas, [0.0; 2], true, false, &[], 0);
    assert_eq!(many_inline.plan.into_plan(), many_vec.plan);
}

#[test]
fn trim_and_fast_diff_with_clean_spans_match_general_path_bit_for_bit() {
    use crate::render::upload::prefix::{UploadCleanSpan, UploadCleanSpans};

    let size = (1600u32, 1000u32);
    let n = 1024usize;
    let base: Vec<Instance> = (0..n)
        .map(|i| mk_glyph(80.0 + (i % 64) as f32 * 8.0, 60.0 + (i / 64) as f32 * 12.0, i as f32))
        .collect();

    // 1. `trim_common_edges_with_suffix` matches unskipped trim for identical, overlapping, and
    //    unequal-length slices (where `skip_suffix` must be ignored).
    for &(sp, ss) in &[(0, 0), (0, n), (n, 0), (64, 128), (600, 600), (n + 10, n + 10)] {
        assert_eq!(trim::trim_common_edges_with_suffix(&base, &base, sp, ss), (n, 0));
    }
    let mut grown = base.clone();
    grown.insert(200, mk_rect(10.0, 10.0, 8.0, 8.0, 9000.0));
    assert_eq!(
        trim::trim_common_edges_with_suffix(&base, &grown, 128, n),
        trim::trim_common_edges(&base, &grown, 0),
        "unequal-length trim must ignore skip_suffix",
    );

    // 2. Early spinner + mid edit + late caret: interior spans cover most of [20..991) across both
    //    block-aligned and sub-block boundaries, staying on the zero-HashMap fast path.
    let mut edited = base.clone();
    edited[20] = mk_rect(12.0, 20.0, 14.0, 14.0, 9001.0);
    edited[25] = mk_rect(32.0, 20.0, 14.0, 14.0, 9002.0);
    edited[520] = mk_rect(500.0, 420.0, 18.0, 14.0, 9003.0);
    edited[990] = mk_rect(1420.0, 920.0, 2.0, 18.0, 9004.0);
    assert_eq!(
        trim::trim_common_edges_with_suffix(&base, &edited, 20, 33),
        trim::trim_common_edges(&base, &edited, 0),
    );
    let span_sets = [
        UploadCleanSpans::from_edges_and_spans(
            20,
            &[UploadCleanSpan::new(26, 515), UploadCleanSpan::new(530, 985)],
            33,
            n,
            true,
        ),
        UploadCleanSpans::from_edges_and_spans(
            0,
            &[
                UploadCleanSpan::new(26, 40),
                UploadCleanSpan::new(64, 192),
                UploadCleanSpan::new(193, 515),
                UploadCleanSpan::new(521, 990),
            ],
            0,
            n,
            true,
        ),
    ];
    for (k, spans) in span_sets.into_iter().enumerate() {
        let mut s_fast = Scratch::default();
        let mut s_gen = Scratch::default();
        let got = diff::changed_with_clean_spans(&base, &edited, size, &mut s_fast, spans);
        let exp = changed_general(&base, &edited, size, &mut s_gen);
        assert_eq!(got, exp, "span set {k} must match changed_general bit-for-bit");
        assert_eq!(s_fast.counts_capacity(), 0, "span set {k} must stay off HashMap");
    }

    // 3. Cancelling swap outside certified clean spans still delegates cleanly to general path.
    let mut swapped = base.clone();
    swapped.swap(20, 520);
    let swap_spans = UploadCleanSpans::from_edges_and_spans(
        20,
        &[UploadCleanSpan::new(21, 520)],
        n - 521,
        n,
        true,
    );
    let mut s_swap = Scratch::default();
    let mut s_swap_gen = Scratch::default();
    assert_eq!(
        diff::changed_with_clean_spans(&base, &swapped, size, &mut s_swap, swap_spans),
        changed_general(&base, &swapped, size, &mut s_swap_gen),
    );

    // 4. Unequal-length diff drops suffix/interior spans and matches `changed_general`.
    let unequal_spans = UploadCleanSpans::from_edges_and_spans(
        100,
        &[UploadCleanSpan::new(250, 800)],
        100,
        base.len(),
        true,
    );
    let mut s_un = Scratch::default();
    let mut s_un_gen = Scratch::default();
    assert_eq!(
        diff::changed_with_clean_spans(&base, &grown, size, &mut s_un, unequal_spans),
        changed_general(&base, &grown, size, &mut s_un_gen),
    );

    // 5. `Damage::plan_with_images_surfaces_scroll_hint_most_and_spans_inline` matches prefix-only plan.
    let clear = [0.1, 0.1, 0.1, 1.0];
    let atlas = GlyphAtlas::default();
    let mut d_spans = Damage::default();
    let mut d_ref = Damage::default();
    let _ = d_spans.plan_with_images_surfaces_scroll_hint_and_most_inline(None, &base, size, clear, 1, atlas, [0.0; 2], true, &[], &[], 0, false, false, MOST_PCT);
    let _ = d_ref.plan_with_images_surfaces_scroll_hint_and_most_inline(None, &base, size, clear, 1, atlas, [0.0; 2], true, &[], &[], 0, false, false, MOST_PCT);
    let p_spans = d_spans.plan_with_images_surfaces_scroll_hint_most_and_spans_inline(Some(&base), &edited, size, clear, 1, atlas, [0.0; 2], true, &[], &[], span_sets[0], false, false, MOST_PCT);
    let p_ref = d_ref.plan_with_images_surfaces_scroll_hint_and_most_inline(Some(&base), &edited, size, clear, 1, atlas, [0.0; 2], true, &[], &[], 20, false, false, MOST_PCT);
    assert_eq!(p_spans.plan.into_plan(), p_ref.plan.into_plan());
}

#[test]
fn hash_distinguishes_every_single_bit_flip_across_instance_bytes() {
    let populated = Instance {
        rect: [12.5, 34.25, 180.0, 42.0],
        radii: [4.0, 6.0, 8.0, 10.0],
        fill: [0.2, 0.4, 0.6, 1.0],
        border: [0.9, 0.8, 0.7, 0.5],
        params: [1.5, KIND_RECT, 2.0, 1.0],
        uv: [0.1, 0.2, 0.3, 0.4],
        clip: [0.0, 0.0, 1280.0, 720.0],
        fade: [0x1122_3344, 0x5566_7788, 0x99aa_bbcc, 0xddee_ff00],
    };
    for (label, base) in [("zeroed", Instance::zeroed()), ("populated", populated)] {
        let base_h = diff::hash(&base);
        for byte_idx in 0..std::mem::size_of::<Instance>() {
            for bit in 0..8u8 {
                let mut flipped = base;
                bytemuck::bytes_of_mut(&mut flipped)[byte_idx] ^= 1u8 << bit;
                assert_ne!(
                    diff::hash(&flipped),
                    base_h,
                    "{label}: flipping byte {byte_idx} bit {bit} collided with base hash",
                );
            }
        }
    }
}

#[test]
fn fast_diff_skips_disjoint_unchanged_spatial_layer_and_delegates_when_diff_inside() {
    let size = (1280u32, 720u32);
    let mut base: Vec<Instance> = (0..200).map(|i| mk_rect((i % 20) as f32 * 40.0, (i / 20) as f32 * 30.0, 20.0, 20.0, 0.2)).collect();
    base[10] = Instance::begin_layer([40.0, 40.0, 160.0, 120.0], NO_CLIP, LayerSpec { blur: 8.0, ..Default::default() });
    base[20] = Instance::end_layer();

    let mut outside = base.clone();
    outside[5].fill[0] = 0.8;
    outside[150].fill[0] = 0.9;
    let (_, s_out) = assert_parity(&base, &outside, size, "diff outside closed spatial layer");
    assert_eq!(s_out.counts_capacity(), 0, "disjoint unchanged spatial layer must stay on fast path");

    let mut inside = base.clone();
    inside[5].fill[0] = 0.7;
    inside[15].fill[0] = 0.9;
    inside[150].fill[0] = 0.8;
    let _ = assert_parity(&base, &inside, size, "diff inside closed spatial layer");
}
