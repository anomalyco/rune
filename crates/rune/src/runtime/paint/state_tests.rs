#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::el::{Align, Side};
use crate::{Cx, El, Env, Runtime, col, el};

fn reference_order(
    tree: &types::TreeState,
    sticky_of: impl Fn(usize) -> bool,
) -> (Vec<u32>, Vec<u32>) {
    let n = tree.live_len();
    let mut first = vec![u32::MAX; n + 1];
    let mut next = vec![u32::MAX; n];
    let has_sticky_sibling = |parent: usize, paint_order: i32| {
        tree.has_sticky
            && (0..n).any(|j| {
                sticky_of(j)
                    && tree.node(j).parent().map_or(0, |p| p + 1) == parent
                    && i32::from(tree.node(j).vis.paint_order) == paint_order
            })
    };
    let mut ranks: Vec<((i32, u8), usize)> = (0..n)
        .map(|i| {
            let nd = tree.node(i);
            let parent = nd.parent().map_or(0, |p| p + 1);
            let paint_order = i32::from(nd.vis.paint_order);
            let place = if !tree.has_sticky {
                0
            } else if nd.above.is_some() || nd.handlers.modal.is_some() {
                if has_sticky_sibling(parent, paint_order) { 2 } else { 0 }
            } else if sticky_of(i) {
                1
            } else {
                0
            };
            ((paint_order, place), i)
        })
        .collect();
    ranks.sort_unstable();
    for &(_, i) in ranks.iter().rev() {
        let parent = tree.node(i).parent().map_or(0, |p| p + 1);
        next[i] = first[parent];
        first[parent] = i as u32;
    }
    (first, next)
}

#[test]
fn update_layer_paint_order_matches_full_sort_across_ranks_and_sticky() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let group_a = col().key("a").size(100.0, 100.0).children([
            el().key("a-z0").size(10.0, 10.0),
            el().key("a-pos").size(10.0, 10.0).paint_order(5),
            el().key("a-neg-min").size(10.0, 10.0).paint_order(i16::MIN),
            el().key("a-sticky-1").size(10.0, 10.0).sticky_top(0.0),
            el().key("a-z1").size(10.0, 10.0),
            el().key("a-neg-sticky").size(10.0, 10.0).paint_order(-1).sticky_top(0.0),
            el().key("a-neg-tie-1").size(10.0, 10.0).paint_order(-1),
            el().key("a-neg-tie-2").size(10.0, 10.0).paint_order(-1),
            el().key("a-above-neg")
                .size(10.0, 10.0)
                .paint_order(-1)
                .anchored("a-z0", Side::Bottom, Align::Start, 0.0),
            el().key("a-modal").size(10.0, 10.0).modal(false, |_: &mut ()| {}),
            el().key("a-sticky-2").size(10.0, 10.0).sticky_top(4.0),
            el().key("a-pos-max").size(10.0, 10.0).paint_order(i16::MAX),
            el().key("a-pos-tie").size(10.0, 10.0).paint_order(5),
            el().key("a-z2").size(10.0, 10.0),
        ]);
        let group_b = col().key("b").size(100.0, 100.0).children(
            (0..64).map(|k| el().key(format!("b-{k}")).size(4.0, 4.0)),
        );
        col().w_full().h_full().children([group_a, group_b])
    }

    let mut rt = Runtime::new((), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let check_case = |rt: &mut Runtime<()>, label: &str| {
        let core = rt.core_mut();
        let tree = &core.tree;
        let sticky_of = |i: usize| tree.node(i).sticky.as_deref().is_some_and(crate::el::Sticky::has_edge);
        let (exp_first, exp_next) = reference_order(tree, sticky_of);
        core.paint.update_layer_paint_order(tree, None, &[], |_| false, sticky_of, |_| false);
        assert_eq!(core.paint.order_first, exp_first, "{label}: order_first mismatch");
        assert_eq!(core.paint.order_next, exp_next, "{label}: order_next mismatch");
    };

    // Mixed negative, zero, positive paint_order + sticky + anchored + modal.
    check_case(&mut rt, "mixed-sticky-and-paint-order");
    let non_zero_count = rt.core().paint.order_ranks.len();
    assert!(
        non_zero_count < 16 && rt.core().tree.live_len() > 75,
        "only non-default-rank nodes should enter order_ranks (got {non_zero_count} of {})",
        rt.core().tree.live_len(),
    );

    // Same tree with `has_sticky = false` (paint_order only).
    rt.core_mut().tree.has_sticky = false;
    check_case(&mut rt, "paint-order-only");

    // All-zero ranks even when `has_paint_order = true`.
    rt.core_mut().tree.for_each_node_mut(|n| {
        if n.vis.paint_order != 0 {
            n.vis.cold_mut().paint_order = 0;
        }
    });
    rt.core_mut().tree.has_paint_order = true;
    check_case(&mut rt, "all-zero");
    assert!(rt.core().paint.order_ranks.is_empty());

    // All-negative ranks.
    let mut i = 0usize;
    rt.core_mut().tree.for_each_node_mut(|n| {
        n.vis.cold_mut().paint_order = -((i % 5) as i16 + 1);
        i += 1;
    });
    check_case(&mut rt, "all-negative");

    // All-positive ranks.
    let mut i = 0usize;
    rt.core_mut().tree.for_each_node_mut(|n| {
        n.vis.cold_mut().paint_order = (i % 5) as i16 + 1;
        i += 1;
    });
    check_case(&mut rt, "all-positive");

    // Empty tree with both flags enabled.
    rt.core_mut().tree.clear_slots_for_test();
    rt.core_mut().tree.has_paint_order = true;
    rt.core_mut().tree.has_sticky = true;
    rt.core_mut().tree.has_above = false;
    rt.core_mut().tree.has_raise = false;
    check_case(&mut rt, "empty");
    assert_eq!(rt.core().paint.order_first, vec![u32::MAX]);
    assert!(rt.core().paint.order_next.is_empty());
    assert!(rt.core().paint.layer_paint_order().is_empty());
}

#[test]
fn bitvec_boundary_indices_copy_iter_and_memory_accounting() {
    let mut bv = BitVec::new();
    assert_eq!(bv.len(), 0);
    assert_eq!(bv.heap_bytes(), 0);
    assert_eq!(bv.get(0), None);

    bv.clear_and_resize(129);
    assert_eq!(bv.len(), 129);
    assert_eq!(bv.word_capacity() * std::mem::size_of::<u64>(), bv.heap_bytes());
    assert!(bv.heap_bytes() >= 3 * std::mem::size_of::<u64>());
    assert_eq!(bv.get(129), None);

    let boundary = [0usize, 1, 63, 64, 65, 127, 128];
    for &idx in &boundary {
        assert!(!bv[idx]);
        assert_eq!(bv.get(idx).copied(), Some(false));
        bv.set(idx, true);
        assert!(bv[idx]);
        assert_eq!(bv.get(idx).copied(), Some(true));
    }
    assert_eq!(bv.iter_ones().collect::<Vec<_>>(), boundary);

    // Clear one bit and verify `or_assign` restores it without disturbing neighbours.
    bv.set(64, false);
    assert!(!bv[64]);
    assert!(bv[63] && bv[65]);
    bv.or_assign(64, false);
    assert!(!bv[64]);
    bv.or_assign(64, true);
    assert!(bv[64]);

    // Word-aligned copy across 64-bit boundaries (`dst & 63 == src & 63`).
    let mut dst_aligned = BitVec::new();
    dst_aligned.clear_and_resize(192);
    dst_aligned.copy_range_from(63, &bv, 63, 66);
    assert!(dst_aligned.range_eq(63, &bv, 63, 66));
    assert!(!dst_aligned[62]);
    assert!(dst_aligned[63] && dst_aligned[64] && dst_aligned[65]);
    assert!(dst_aligned[127] && dst_aligned[128]);
    assert!(!dst_aligned[129]);

    // Unaligned copy across 64-bit boundaries (`dst & 63 != src & 63`).
    let mut dst_unaligned = BitVec::new();
    dst_unaligned.clear_and_resize(192);
    dst_unaligned.copy_range_from(10, &bv, 60, 69);
    assert!(dst_unaligned.range_eq(10, &bv, 60, 69));
    assert!(dst_unaligned[13]); // src 63
    assert!(dst_unaligned[14]); // src 64
    assert!(dst_unaligned[15]); // src 65
    assert!(dst_unaligned[77]); // src 127
    assert!(dst_unaligned[78]); // src 128

    // `extend_bools_into` matches index reads.
    let mut bools = Vec::new();
    bv.extend_bools_into(&mut bools);
    assert_eq!(bools.len(), 129);
    for (i, &b) in bools.iter().enumerate() {
        assert_eq!(b, bv[i], "bit {i}");
    }

    // Shrinking clears padding bits cleanly so derived `PartialEq` stays exact.
    bv.clear_and_resize(65);
    let mut fresh = BitVec::new();
    fresh.clear_and_resize(65);
    assert_eq!(bv, fresh);
    bv.shrink_tight(64);
    assert!(bv.word_capacity() >= 2);
    // Non-64-multiple tail word (`len = 70`): copy across 63..70 (aligned) and 65..70 (unaligned)
    // and verify trailing padding bits >= 70 stay zero for `iter_ones()` and `PartialEq`.
    let mut tail_src = BitVec::new();
    tail_src.clear_and_resize(70);
    for idx in [0, 62, 63, 64, 67, 69] {
        tail_src.set(idx, true);
    }
    let mut tail_aligned = BitVec::new();
    tail_aligned.clear_and_resize(70);
    tail_aligned.copy_range_from(63, &tail_src, 63, 7);
    assert_eq!(tail_aligned.iter_ones().collect::<Vec<_>>(), vec![63, 64, 67, 69]);
    let mut tail_expected = BitVec::new();
    tail_expected.clear_and_resize(70);
    for idx in [63, 64, 67, 69] {
        tail_expected.set(idx, true);
    }
    assert_eq!(tail_aligned, tail_expected);

    let mut tail_unaligned = BitVec::new();
    tail_unaligned.clear_and_resize(70);
    tail_unaligned.copy_range_from(65, &tail_src, 62, 5);
    assert_eq!(tail_unaligned.iter_ones().collect::<Vec<_>>(), vec![65, 66, 67]);
    let mut tail_unaligned_expected = BitVec::new();
    tail_unaligned_expected.clear_and_resize(70);
    for idx in [65, 66, 67] {
        tail_unaligned_expected.set(idx, true);
    }
    assert_eq!(tail_unaligned, tail_unaligned_expected);
}

#[test]
fn paint_state_lazy_growth_and_scale_vecs_stay_zero_cap_until_needed() {
    struct State {
        use_growth: bool,
        grow_tall: bool,
        scale: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut list = col().key("list").size(200.0, 200.0);
        if s.use_growth {
            list = list.growth(crate::GrowthSpec::default());
        }
        list = list.children((0..70).map(|k| {
            let h = if k == 0 && s.grow_tall { 36.0 } else { 12.0 };
            el().key(format!("r-{k}")).size(100.0, h)
        }));
        let mut root = col().key("root").size(300.0, 300.0).child(list);
        if (s.scale - 1.0).abs() > 1e-5 {
            root = root.child(el().key("scaled").size(40.0, 40.0).scale(s.scale));
        }
        root
    }

    let mut rt = Runtime::new(
        State { use_growth: false, grow_tall: false, scale: 1.0 },
        view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let n_nodes = rt.core().tree.live_len();
    assert!(n_nodes > 64, "exercise multi-word BitVec (`seen`)");
    let paint = &rt.core().paint;
    assert_eq!(paint.row_dy.capacity(), 0, "row_dy stays 0 capacity without GrowthSpec");
    assert_eq!(paint.row_h.capacity(), 0, "row_h stays 0 capacity without GrowthSpec");
    assert_eq!(paint.row_mask.capacity(), 0, "row_mask stays 0 capacity without GrowthSpec");
    assert_eq!(paint.drawn_scale.capacity(), 0, "drawn_scale stays 0 capacity when all scales == 1.0");
    assert_eq!(paint.seen.len(), n_nodes);
    assert!(paint.seen.heap_bytes() < n_nodes, "BitVec uses < 1 B/node");
    for i in 0..n_nodes {
        assert_eq!(paint.row_dy_at(i), 0.0);
        assert_eq!(paint.row_h_at(i), -1.0);
        assert_eq!(paint.row_mask_at(i), -1.0);
        assert_eq!(paint.drawn_scale_at(i), 1.0);
    }

    // Activate a non-unit scale: `drawn_scale` materializes losslessly while growth vecs stay 0 cap.
    rt.update(|s, tx| {
        tx.instant();
        s.scale = 0.5;
    });
    rt.frame(1.0 / 60.0);
    let n_scaled = rt.core().tree.live_len();
    let scaled_idx = rt
        .core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some("scaled"))
        .expect("scaled node");
    let root_idx = 0;
    assert_eq!(rt.core().paint.drawn_scale.len(), n_scaled);
    assert!((rt.core().paint.drawn_scale_at(scaled_idx) - 0.5).abs() <= 1e-5);
    assert_eq!(rt.core().paint.drawn_scale_at(root_idx), 1.0);
    assert_eq!(rt.core().paint.row_dy.capacity(), 0);
    assert_eq!(rt.core().paint.row_h.capacity(), 0);
    assert_eq!(rt.core().paint.row_mask.capacity(), 0);

    // Return to unit scale + activate settled `GrowthSpec`: settled stack keeps growth vecs empty.
    rt.update(|s, tx| {
        tx.instant();
        s.scale = 1.0;
        s.use_growth = true;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().paint.row_dy.is_empty(), "settled growth stack leaves row_dy empty");
    assert!(rt.core().paint.row_h.is_empty(), "settled growth stack leaves row_h empty");
    assert!(rt.core().paint.row_mask.is_empty(), "settled growth stack leaves row_mask empty");

    // Trigger an active growth transition: growth vecs materialize, `drawn_scale` stays empty.
    rt.update(|s, _| s.grow_tall = true);
    rt.frame(1.0 / 60.0);
    let n_growth = rt.core().tree.slot_cap();
    let list_idx = rt
        .core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some("list"))
        .expect("list node");
    assert!(rt.core().paint.drawn_scale.is_empty(), "drawn_scale stays empty on unscaled frame");
    assert_eq!(rt.core().paint.row_dy.len(), n_growth);
    assert_eq!(rt.core().paint.row_h.len(), n_growth);
    assert_eq!(rt.core().paint.row_mask.len(), n_growth);
    assert!(rt.core().paint.row_h_at(list_idx) >= 0.0, "growth stack publishes its row_h");
}
#[test]
fn scaled_capture_preserves_empty_drawn_scale_and_keep_copy_materializes_lazily() {
    let mut rt = Runtime::new(
        (),
        |_, _| col().size(200.0, 200.0).child(el().key("card").size(80.0, 40.0)),
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().paint.drawn_scale.is_empty());
    assert_eq!(rt.core().paint.drawn_scale.capacity(), 0);

    let _scaled = rt
        .paint_subtree_at_scale("card", 2.0)
        .expect("2x subtree capture must succeed");
    assert!(
        rt.core().paint.drawn_scale.is_empty(),
        "isolated 2x scaled capture must restore empty drawn_scale",
    );

    // `copy_kept_drawn_scale` keeps destination empty on all-1.0 slices and materializes
    // `[1.0; n]` on the first non-unit copied scale.
    let mut paint = PaintState::new();
    paint.drawn.resize(6, [0.0; 4]);
    paint.keep.or_insert().drawn_scale = vec![1.0, 1.0, 0.5, 0.25, 1.0, 1.0];
    paint.copy_kept_drawn_scale(0, 0, 2);
    assert!(paint.drawn_scale.is_empty());
    paint.copy_kept_drawn_scale(2, 2, 2);
    assert_eq!(paint.drawn_scale, vec![1.0, 1.0, 0.5, 0.25, 1.0, 1.0]);
}

#[test]
fn inh_size_and_indexed_clip_table_including_overflow_spill() {
    assert!(
        std::mem::size_of::<Inh>() <= 32,
        "Inh must stay <= 32 B, got {} B",
        std::mem::size_of::<Inh>()
    );
    assert_eq!(std::mem::size_of::<Inh>(), 32);

    let mut paint = PaintState::new();
    let mut cold = InhCold::DEFAULT;

    // Default (NO_CLIP, NO_CLIP) uses sentinel 0 with zero table allocations.
    let cid0 = paint.store_inh_clips(inh::CLIP_DEFAULT, NO_CLIP, NO_CLIP, &mut cold);
    assert_eq!(cid0, inh::CLIP_DEFAULT);
    assert!(paint.inh_clips.is_empty());

    // Distinct clips deduplicate via parent_clip_id and recent-tail scan.
    let c1 = [10.0, 20.0, 300.0, 400.0];
    let pc1 = [10.0, 48.0, 300.0, 400.0];
    let cid1 = paint.store_inh_clips(inh::CLIP_DEFAULT, c1, pc1, &mut cold);
    assert_eq!(cid1, 1);
    assert_eq!(paint.store_inh_clips(cid1, c1, pc1, &mut cold), cid1);
    assert_eq!(paint.store_inh_clips(inh::CLIP_DEFAULT, c1, pc1, &mut cold), cid1);
    assert_eq!(paint.inh_clips.len(), 1);

    let h1 = Inh { clip_id: cid1, ..Inh::default() };
    assert_eq!(paint.inh_clips_of(&h1), (c1, pc1));

    // Filling past 65,534 distinct pairs spills cleanly into `InhCold::clip_spill`.
    let max_inline = inh::CLIP_OVERFLOW as usize - 1;
    let base_bytes = paint.scratch_retained_bytes();
    let cap_before = paint.inh_clips.capacity();
    for k in 1..max_inline {
        let f = k as f32;
        let cid = paint.store_inh_clips(
            inh::CLIP_DEFAULT,
            [0.0, f, 100.0, f + 50.0],
            [0.0, f + 1.0, 100.0, f + 50.0],
            &mut cold,
        );
        assert_eq!(cid, (k + 1) as u16);
    }
    assert_eq!(paint.inh_clips.len(), max_inline);
    let cap_after = paint.inh_clips.capacity();
    let after_bytes = paint.scratch_retained_bytes();
    assert_eq!(
        after_bytes - base_bytes,
        (cap_after - cap_before) * std::mem::size_of::<([f32; 4], [f32; 4])>(),
        "scratch_retained_bytes must track inh_clips capacity exactly"
    );

    let spill_c = [1.0, 2.0, 3.0, 4.0];
    let spill_pc = [5.0, 6.0, 7.0, 8.0];
    let mut spill_cold = InhCold::DEFAULT;
    let spill_cid = paint.store_inh_clips(inh::CLIP_DEFAULT, spill_c, spill_pc, &mut spill_cold);
    assert_eq!(spill_cid, inh::CLIP_OVERFLOW);
    assert_eq!(spill_cold.clip_spill, Some((spill_c, spill_pc)));
    let spill_cold_idx = paint.store_inh_cold(0, spill_cold);
    assert_ne!(spill_cold_idx, 0);
    let mut h_spill = Inh { clip_id: spill_cid, cold: spill_cold_idx, ..Inh::default() };
    assert_eq!(paint.inh_clips_of(&h_spill), (spill_c, spill_pc));

    // Crossing the 65,534 spill boundary with identical resolved clips must preserve inh_keys
    // and InhCold equality (clip_spill is excluded from default/hash checks).
    assert!(spill_cold.is_default_sans_clip_spill());
    assert!(spill_cold.eq_sans_clip_spill(&InhCold::DEFAULT));
    let k_inline = inh::inh_keys(&Inh::default(), &inh::InhMod::DEFAULT, &InhCold::DEFAULT, true, (spill_c, spill_pc));
    let k_spilled = inh::inh_keys(&h_spill, &inh::InhMod::DEFAULT, &spill_cold, false, (spill_c, spill_pc));
    assert_eq!(k_inline, k_spilled, "clip_spill must not perturb inh_keys across spill boundary");

    // Resetting an overflowed Inh back to NO_CLIP clears the spill cleanly.
    paint.set_inh_clips(&mut h_spill, inh::CLIP_DEFAULT, NO_CLIP, NO_CLIP);
    assert_eq!(h_spill.clip_id, inh::CLIP_DEFAULT);
    assert_eq!(paint.inh_clips_of(&h_spill), (NO_CLIP, NO_CLIP));
    assert_eq!(paint.inh_cold_of(&h_spill).clip_spill, None);

    // Non-default InhMod interning deduplicates, preserves bit-exact fields, and tracks retained bytes.
    assert_eq!(paint.store_inh_mod(0, inh::InhMod::DEFAULT), 0);
    assert!(paint.inh_mods.is_empty());
    let m1 = inh::InhMod { paint_opacity: 0.5, hit_opacity: 0.75, scale: 1.5, group: 0.25, mark: 9, turn: 2 };
    let cap_m0 = paint.inh_mods.capacity();
    let bytes_m0 = paint.scratch_retained_bytes();
    let mid1 = paint.store_inh_mod(0, m1);
    assert_eq!(mid1, 1);
    assert_eq!(paint.store_inh_mod(mid1, m1), mid1, "parent mod_id O(1) inheritance");
    assert_eq!(paint.store_inh_mod(0, m1), mid1, "tail dedup");
    assert_eq!(paint.inh_mods.len(), 1);
    let h_mod = Inh { mod_id: mid1, ..Inh::default() };
    assert!(paint.inh_mod_of(&h_mod).eq_bits(&m1));
    let cap_m1 = paint.inh_mods.capacity();
    assert_eq!(
        paint.scratch_retained_bytes() - bytes_m0,
        (cap_m1 - cap_m0) * std::mem::size_of::<inh::InhMod>(),
        "scratch_retained_bytes must track inh_mods capacity"
    );
    let k_def = inh::inh_keys(&Inh::default(), &inh::InhMod::DEFAULT, &InhCold::DEFAULT, true, (NO_CLIP, NO_CLIP));
    let k_mod = inh::inh_keys(&h_mod, paint.inh_mod_of(&h_mod), &InhCold::DEFAULT, true, (NO_CLIP, NO_CLIP));
    assert_ne!(k_def, k_mod, "non-default InhMod must distinguish inh_keys");
}

#[test]
fn inh_mods_stays_bounded_across_500_animation_only_ticks() {
    let mut paint = PaintState::new();
    let shared_mod = inh::InhMod { paint_opacity: 0.8, hit_opacity: 0.8, scale: 1.0, group: 0.0, mark: 0, turn: 0 };
    let shared_id = paint.store_inh_mod(0, shared_mod);
    assert_eq!(shared_id, 1);
    paint.inh_scratch = vec![
        Inh { mod_id: shared_id, ..Inh::default() },
        Inh { mod_id: shared_id, ..Inh::default() },
        Inh { mod_id: 0, ..Inh::default() },
    ];
    for tick in 1..=500u32 {
        let v = 0.1 + 0.8 * ((tick % 97) as f32 / 97.0);
        paint.update_inh_mod_at_anim(1, |m| {
            m.paint_opacity = v;
            m.hit_opacity = v;
        });
        paint.update_inh_mod_at_anim(2, |m| {
            m.hit_opacity = v * 0.5;
            m.scale = 1.0 + v * 0.25;
        });
        assert_eq!(paint.inh_mod_of(&paint.inh_scratch[0]).paint_opacity.to_bits(), 0.8f32.to_bits());
        assert_eq!(paint.inh_mod_of(&paint.inh_scratch[1]).paint_opacity.to_bits(), v.to_bits());
        assert_eq!(paint.inh_mod_of(&paint.inh_scratch[2]).hit_opacity.to_bits(), (v * 0.5).to_bits());
    }
    assert_eq!(
        paint.inh_mods.len(),
        3,
        "500 animation-only ticks across 2 animated nodes must stay bounded to build_len (1) + 2 slots, got {}",
        paint.inh_mods.len(),
    );

    // End-to-end continuous LoopSpec::opacity ticks via animation-only loop_step stay strictly bounded.
    let mut rt = crate::Runtime::new(
        (),
        |_, _| {
            crate::col().size(200.0, 80.0).child(
                crate::el()
                    .key("pulse")
                    .size(40.0, 20.0)
                    .fill(crate::Color::WHITE)
                    .looping(rune_motion::LoopSpec::opacity(1.0, 0.0, 0.2, 0.8)),
            )
        },
        (200.0, 80.0),
        crate::Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    let base_len = rt.core().paint.inh_mods.len();
    for _ in 0..500 {
        if rt.core_mut().loop_step(1.0 / 120.0).is_err() {
            rt.frame(1.0 / 120.0);
        }
    }
    let after_len = rt.core().paint.inh_mods.len();
    assert!(
        after_len <= base_len + 4,
        "500 continuous opacity ticks must keep inh_mods bounded: base={base_len}, after={after_len}",
    );
}

#[test]
fn sticky_frame_table_interns_bands_handles_overflow_and_preserves_sticky_scroll_parity() {
    use crate::{Color, ScrollSpec, row, text};

    // 1. Direct table test: 500 nodes across 2 viewport bands reuse <= 3 distinct band entries.
    let mut tbl = inh::StickyFrameTable::new();
    tbl.prepare(500);
    let vp_a = [0.0, 200.0, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY];
    let vp_b = [200.0, 400.0, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY];
    tbl.set(1, vp_a);
    for i in 2..250 {
        tbl.set_from_parent_band(i, Some(i - 1));
    }
    tbl.set(250, vp_b);
    for i in 251..500 {
        tbl.set_from_parent_band(i, Some(i - 1));
    }
    assert_eq!(tbl.distinct_bands(), 2);
    assert_eq!(tbl[0], sticky::UNBOUNDED);
    assert_eq!(tbl[120], vp_a);
    assert_eq!(tbl[499], vp_b);

    let mut copy_tbl = inh::StickyFrameTable::new();
    copy_tbl.prepare(500);
    copy_tbl.copy_range_from(0, 0, 500, &tbl);
    assert_eq!(copy_tbl, tbl);
    assert_eq!(copy_tbl.distinct_bands(), 2);

    // 2. Overflow > 65,534 distinct entries round-trips identically through Index & copy_range_from.
    let count = u16::MAX as usize + 8;
    let mut big = inh::StickyFrameTable::new();
    big.prepare(count);
    for i in 0..count {
        let v = i as f32;
        big.set(i, [v, v + 1.0, v + 2.0, v + 3.0, 0.0, 100.0, 0.0, 100.0]);
    }
    assert_eq!(big[count - 1], [(count - 1) as f32, count as f32, (count + 1) as f32, (count + 2) as f32, 0.0, 100.0, 0.0, 100.0]);
    let sliced = big.slice_clone(count - 16..count);
    for k in 0..16 {
        assert_eq!(sliced[k], big[count - 16 + k]);
    }

    // 3. End-to-end sticky + scroll parity: compact StickyFrameTable keeps distinct bands tiny
    //    while matching fresh paint byte-for-byte.
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut content = col().key("content").w_full().gap(4.0);
        for s in 0..4usize {
            let mut sec = col().key(format!("sec-{s}")).w_full().gap(2.0);
            sec = sec.child(
                row()
                    .key(format!("hdr-{s}"))
                    .size(220.0, 24.0)
                    .fill(Color::WHITE)
                    .sticky_top(0.0)
                    .child(text(format!("Header {s}")).color(Color::BLACK)),
            );
            for r in 0..40usize {
                sec = sec.child(
                    el().key(format!("row-{s}-{r}"))
                        .size(220.0, 16.0)
                        .fill(Color { r: 0.2, g: 0.25, b: 0.3, a: 1.0 }),
                );
            }
            content = content.child(sec);
        }
        col()
            .key("scroller")
            .size(240.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(content)
    }

    let mut rt_copy = Runtime::new((), view, (260.0, 220.0), Env::new(true, 1.0));
    let mut rt_fresh = Runtime::new((), view, (260.0, 220.0), Env::new(true, 1.0));
    rt_copy.set_paint_keep_strict(true);
    rt_copy.core_mut().paint.keep.or_insert().force_copy = true;
    for r in [&mut rt_copy, &mut rt_fresh] {
        r.frame(0.0);
        r.frame(1.0 / 60.0);
    }
    assert!(
        rt_copy.core().scroll.sticky_frame.distinct_bands() <= 16,
        "expected compact sticky bands (<= 16), got {} for {} nodes",
        rt_copy.core().scroll.sticky_frame.distinct_bands(),
        rt_copy.core().tree.live_len()
    );
    for step in 1..=5u32 {
        let y = step as f32 * 36.0;
        for r in [&mut rt_copy, &mut rt_fresh] {
            r.update(|_, tx| tx.scroll_to_y("scroller", y));
        }
        rt_copy.frame(1.0 / 60.0);
        rt_fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt_fresh.frame(1.0 / 60.0);
        assert_eq!(rt_copy.paint_keep_mismatches(), 0, "step {step}");
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&rt_copy.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&rt_fresh.core().instances),
            "step {step}: sticky instances differ"
        );
        assert_eq!(rt_copy.core().scroll.sticky_frame, rt_fresh.core().scroll.sticky_frame);
    }
}

#[test]
fn u32_paint_order_scratch_uses_four_byte_indices() {
    let paint = PaintState::new();
    fn elem_size<T>(_: &Vec<T>) -> usize {
        std::mem::size_of::<T>()
    }
    assert_eq!(elem_size(&paint.layer_paint_order), 4);
    assert_eq!(elem_size(&paint.lifted_anchors), 4);
    assert_eq!(elem_size(&paint.order_first), 4);
    assert_eq!(elem_size(&paint.order_next), 4);
    assert_eq!(elem_size(&paint.order_lifted), 4);
    assert_eq!(elem_size(&paint.order_base_rank), 4);
    assert_eq!(elem_size(&paint.order_above), 4);
}

#[test]
fn smooth_scroll_100_steps_keeps_inh_clips_bounded() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    use crate::{Color, ScrollSpec, row};

    const DT: f64 = 1.0 / 600.0;
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let sidebar = col()
            .key("sidebar")
            .size(80.0, 360.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .w_full()
                    .child(el().key("stick").size(80.0, 24.0).fill(Color::WHITE).sticky_top(0.0))
                    .child(el().size(80.0, 600.0)),
            );
        // Place rounded-clipped cards comfortably in the middle of the 360 px viewport so all
        // 100 smooth `loop_step` ticks stay inside the safe rigid-scroll band.
        let mut content = col().key("content").w_full().gap(6.0);
        content = content.child(el().size(200.0, 140.0));
        for i in 0..6usize {
            content = content.child(
                el().key(format!("card-{i}"))
                    .size(200.0, 20.0)
                    .fill(Color { r: 0.15, g: 0.18, b: 0.24, a: 1.0 })
                    .clip_rounded(4.0),
            );
        }
        content = content.child(el().size(200.0, 500.0));
        let scroller = col()
            .key("scroller")
            .size(240.0, 360.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(content);
        row().w_full().h_full().child(sidebar).child(scroller)
    }

    let mut fast = Runtime::new((), view, (340.0, 360.0), Env::new(true, 1.0));
    let mut ref_rt = Runtime::new((), view, (340.0, 360.0), Env::new(true, 1.0));
    for rt in [&mut fast, &mut ref_rt] {
        rt.set_font_smoothing(crate::FontSmoothing::Windfoil);
        rt.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
        rt.set_system_reduced_motion(false);
    }
    fast.wall_start = Some(crate::time::now());
    fast.frame(0.0);
    ref_rt.frame(0.0);
    assert!(fast.core().tree.has_sticky, "tree must exercise StickyFrameTable");
    fast.update(|_, tx| tx.scroll_to("scroller", 0.0, 16.0));
    ref_rt.update(|_, tx| tx.scroll_to("scroller", 0.0, 16.0));
    fast.frame(DT);
    ref_rt.frame(DT);

    let base_clips = fast.core().paint.inh_clips.len();
    let base_cold = fast.core().paint.inh_cold.len();
    let base_sticky = fast.core().scroll.sticky_frame.frames_len();

    for step in 0..100u32 {
        let res = fast.core_mut().loop_step(DT);
        assert!(res.is_ok(), "step {step}: expected fast loop_step scroll hit, got {res:?}");
        ref_rt.frame(DT);
        assert!(
            fast.core().paint.inh_clips.len() <= base_clips + 16,
            "step {step}: inh_clips grew unboundedly (base={base_clips}, cur={})",
            fast.core().paint.inh_clips.len()
        );
        assert!(
            fast.core().paint.inh_cold.len() <= base_cold + 16,
            "step {step}: inh_cold grew unboundedly (base={base_cold}, cur={})",
            fast.core().paint.inh_cold.len()
        );
        assert!(
            fast.core().scroll.sticky_frame.frames_len() <= base_sticky + 8,
            "step {step}: sticky_frame bands grew unboundedly (base={base_sticky}, cur={})",
            fast.core().scroll.sticky_frame.frames_len()
        );
    }

    // Resolved clips after 100 loop_step ticks must match ordinary fresh paint across every node.
    let n = fast.core().paint.inh_scratch.len();
    assert_eq!(n, ref_rt.core().paint.inh_scratch.len());
    for i in 0..n {
        let a = fast.core().paint.inh_clips_of(&fast.core().paint.inh_scratch[i]);
        let b = ref_rt.core().paint.inh_clips_of(&ref_rt.core().paint.inh_scratch[i]);
        assert!(
            (0..4).all(|k| (a.0[k] == b.0[k] || (a.0[k] - b.0[k]).abs() <= 1e-3)
                && (a.1[k] == b.1[k] || (a.1[k] - b.1[k]).abs() <= 1e-3)),
            "node {i}: loop_step clips {a:?} differed from fresh build {b:?}"
        );
    }
}

#[test]
fn pooled_ranges_recycles_capacity_across_frames_and_clears_on_rest() {
    clear_range_pool_for_test();
    let ptr_before;
    let cap_before;
    {
        let mut ranges = PooledRanges::take();
        ranges.as_mut_vec().push((1, 0, 5));
        ranges.as_mut_vec().push((2, 3, 9));
        assert_eq!(&*ranges, &[(1, 0, 5), (2, 3, 9)]);
        ptr_before = ranges.as_ptr();
        cap_before = ranges.capacity();
        assert!(cap_before >= 2);
    }
    let reused = PooledRanges::take();
    assert!(reused.is_empty(), "recycled PooledRanges must start cleared");
    assert_eq!(reused.capacity(), cap_before, "PooledRanges must retain capacity across frames");
    assert_eq!(reused.as_ptr(), ptr_before, "PooledRanges must reuse the exact same buffer");
    drop(reused);

    clear_range_pool_for_test();
    let fresh = PooledRanges::take();
    assert_eq!(fresh.capacity(), 0, "idle rest clears cached PooledRanges capacity");
}

#[test]
fn loop_step_into_reuses_caller_buffer_capacity_and_matches_loop_step() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    use crate::{Color, ScrollSpec, row};

    const DT: f64 = 1.0 / 600.0;
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut content = col().key("content").w_full().gap(6.0);
        content = content.child(el().size(200.0, 140.0));
        for i in 0..4usize {
            content = content.child(
                el().key(format!("card-{i}"))
                    .size(200.0, 20.0)
                    .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 }),
            );
        }
        content = content.child(el().size(200.0, 500.0));
        row()
            .w_full()
            .h_full()
            .child(col().key("scroller").size(240.0, 360.0).scroll(ScrollSpec { stick_bottom: false }).child(content))
    }

    let mut rt_into = Runtime::new((), view, (240.0, 360.0), Env::new(true, 1.0));
    let mut rt_alloc = Runtime::new((), view, (240.0, 360.0), Env::new(true, 1.0));
    for rt in [&mut rt_into, &mut rt_alloc] {
        rt.set_font_smoothing(crate::FontSmoothing::Windfoil);
        rt.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
        rt.set_system_reduced_motion(false);
    }
    let now = crate::time::now();
    rt_into.wall_start = Some(now);
    rt_alloc.wall_start = Some(now);
    rt_into.frame(0.0);
    rt_alloc.frame(0.0);
    rt_into.update(|_, tx| tx.scroll_to("scroller", 0.0, 48.0));
    rt_alloc.update(|_, tx| tx.scroll_to("scroller", 0.0, 48.0));
    rt_into.frame(DT);
    rt_alloc.frame(DT);

    let mut scratch = Vec::with_capacity(64);
    let ptr0 = scratch.as_ptr();
    let cap0 = scratch.capacity();
    for step in 0..10u32 {
        rt_into
            .core_mut()
            .loop_step_into(DT, &mut scratch)
            .unwrap_or_else(|why| panic!("step {step}: loop_step_into declined: {why}"));
        let expected = rt_alloc
            .core_mut()
            .loop_step(DT)
            .unwrap_or_else(|why| panic!("step {step}: loop_step declined: {why}"));
        assert_eq!(scratch, expected, "step {step}: loop_step_into must match loop_step");
        assert!(!scratch.is_empty());
        assert_eq!(scratch.as_ptr(), ptr0, "step {step}: loop_step_into must not reallocate scratch");
        assert_eq!(scratch.capacity(), cap0);
    }
}

#[test]
fn mark_ranges_into_and_painted_selection_ranges_into_reuse_capacity_in_node_order() {
    use crate::{TextMark, text};

    fn view(marks: &Vec<TextMark>, cx: &mut Cx<Vec<TextMark>>) -> El {
        if !marks.is_empty() {
            cx.mark_texts(marks.iter().cloned());
        }
        col()
            .child(text("hello rune").key("first").size(120.0, 20.0).selectable(true))
            .child(text("world text").key("second").size(120.0, 20.0).selectable(true))
    }

    let mut rt = Runtime::new(Vec::new(), view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let first_path = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("first"))
        .unwrap()
        .path
        .to_string();
    let second_path = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("second"))
        .unwrap()
        .path
        .to_string();
    rt.state = vec![
        TextMark::new(second_path, 0..5, "world"),
        TextMark::new(first_path.clone(), 0..5, "hello"),
        TextMark::new(first_path, 6..10, "rune"),
    ];
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    let expected_marks = rt.core().mark_ranges();
    assert_eq!(expected_marks.len(), 3);
    assert!(expected_marks[0].0 <= expected_marks[1].0 && expected_marks[1].0 <= expected_marks[2].0);

    let mut buf = Vec::with_capacity(8);
    let ptr = buf.as_ptr();
    let cap = buf.capacity();
    for _ in 0..4 {
        rt.core().mark_ranges_into(&mut buf);
        assert_eq!(buf, expected_marks);
        assert_eq!(buf.as_ptr(), ptr, "mark_ranges_into must reuse caller Vec without realloc");
        assert_eq!(buf.capacity(), cap);
    }

    rt.core().painted_selection_ranges_into(&mut buf);
    assert!(buf.is_empty());
    assert_eq!(buf.as_ptr(), ptr, "painted_selection_ranges_into must retain capacity when empty");
}

#[test]
fn paint_engine_slots_downcast_lazily_and_preserve_identity() {
    use std::any::Any;

    use crate::runtime::paint::PaintSlotExt;

    fn check_slot<S, T>(slot: &mut S)
    where
        S: PaintSlotExt<Target = T>,
    {
        assert!(slot.get().is_none());
        assert!(slot.get_mut().is_none());
        let first = std::ptr::from_ref(slot.or_init());
        assert_eq!(slot.get().map(std::ptr::from_ref), Some(first));
        assert_eq!(slot.get_mut().map(|v| std::ptr::from_mut(v).cast_const()), Some(first));
        assert_eq!(std::ptr::from_ref(slot.or_init()), first);
        assert_eq!(std::ptr::from_mut(slot.or_insert()).cast_const(), first);
    }

    let mut ps = PaintState::new();
    assert!(ps.fast_slot().is_none());
    assert!(ps.fast_slot_mut().is_none());
    assert!(ps.keep.as_slot().is_none());
    assert!(ps.keep.as_slot_mut().is_none());

    check_slot(&mut ps.fast);
    check_slot(&mut ps.pixel_snap);
    check_slot(&mut ps.static_scales);
    check_slot(&mut ps.keep);
    check_slot(&mut ps.node_caches);
    check_slot(&mut ps.text_quads);
    check_slot(&mut ps.isolated_text_quads);
    check_slot(&mut ps.gradient_glyphs);

    assert!(ps.fast_slot().is_some());
    assert!(ps.fast_slot_mut().is_some());
    let fast_any: &dyn Any = ps.fast_slot().expect("initialized fast slot");
    let keep_any: &dyn Any = ps.keep.as_slot().expect("initialized keep slot");
    assert!(fast_any.downcast_ref::<u32>().is_none());
    assert!(keep_any.downcast_ref::<u32>().is_none());

    ps.keep.or_insert().off_once = true;
    ps.fast.or_insert().had_unkeepable_image = true;
    assert!(ps.keep.or_init().off_once);
    assert!(ps.fast.or_init().had_unkeepable_image);

    assert_ne!(
        std::ptr::from_ref(ps.text_quads.or_init()),
        std::ptr::from_ref(ps.isolated_text_quads.or_init()),
    );

    let mut ps2 = PaintState::new();
    let inserted = std::ptr::from_mut(ps2.keep.or_insert()).cast_const();
    assert_eq!(std::ptr::from_ref(ps2.keep.or_init()), inserted);
    assert_eq!(ps2.keep.get().map(std::ptr::from_ref), Some(inserted));
}
