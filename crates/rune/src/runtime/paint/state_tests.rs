use super::*;
use crate::el::{Align, Side};
use crate::{Cx, El, Env, Runtime, col, el};

fn reference_order(
    tree: &types::TreeState,
    sticky_of: impl Fn(usize) -> bool,
) -> (Vec<usize>, Vec<usize>) {
    let n = tree.nodes.len();
    let mut first = vec![n; n + 1];
    let mut next = vec![n; n];
    let mut ranks: Vec<((i32, u8), usize)> = (0..n)
        .map(|i| {
            let nd = &tree.nodes[i];
            let place = if !tree.has_sticky {
                0
            } else if nd.above.is_some() || nd.handlers.modal.is_some() {
                2
            } else if sticky_of(i) {
                1
            } else {
                0
            };
            ((i32::from(nd.vis.paint_order), place), i)
        })
        .collect();
    ranks.sort_unstable();
    for &(_, i) in ranks.iter().rev() {
        let parent = tree.nodes[i].parent().map_or(0, |p| p + 1);
        next[i] = first[parent];
        first[parent] = i;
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
        let sticky_of = |i: usize| tree.nodes[i].sticky.as_deref().is_some_and(crate::el::Sticky::has_edge);
        let (exp_first, exp_next) = reference_order(tree, sticky_of);
        core.paint.update_layer_paint_order(tree, None, &[], |_| false, sticky_of, |_| false);
        assert_eq!(core.paint.order_first, exp_first, "{label}: order_first mismatch");
        assert_eq!(core.paint.order_next, exp_next, "{label}: order_next mismatch");
    };

    // Mixed negative, zero, positive paint_order + sticky + anchored + modal.
    check_case(&mut rt, "mixed-sticky-and-paint-order");
    let non_zero_count = rt.core().paint.order_ranks.len();
    assert!(
        non_zero_count < 16 && rt.core().tree.nodes.len() > 75,
        "only non-default-rank nodes should enter order_ranks (got {non_zero_count} of {})",
        rt.core().tree.nodes.len(),
    );

    // Same tree with `has_sticky = false` (paint_order only).
    rt.core_mut().tree.has_sticky = false;
    check_case(&mut rt, "paint-order-only");

    // All-zero ranks even when `has_paint_order = true`.
    for n in &mut rt.core_mut().tree.nodes {
        if n.vis.paint_order != 0 {
            n.vis.cold_mut().paint_order = 0;
        }
    }
    rt.core_mut().tree.has_paint_order = true;
    check_case(&mut rt, "all-zero");
    assert!(rt.core().paint.order_ranks.is_empty());

    // All-negative ranks.
    for (i, n) in rt.core_mut().tree.nodes.iter_mut().enumerate() {
        n.vis.cold_mut().paint_order = -((i % 5) as i16 + 1);
    }
    check_case(&mut rt, "all-negative");

    // All-positive ranks.
    for (i, n) in rt.core_mut().tree.nodes.iter_mut().enumerate() {
        n.vis.cold_mut().paint_order = (i % 5) as i16 + 1;
    }
    check_case(&mut rt, "all-positive");

    // Empty tree with both flags enabled.
    rt.core_mut().tree.nodes.clear();
    rt.core_mut().tree.has_paint_order = true;
    rt.core_mut().tree.has_sticky = true;
    rt.core_mut().tree.has_above = false;
    rt.core_mut().tree.has_raise = false;
    check_case(&mut rt, "empty");
    assert_eq!(rt.core().paint.order_first, vec![0]);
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
}

#[test]
fn paint_state_lazy_growth_and_scale_vecs_stay_zero_cap_until_needed() {
    struct State {
        use_growth: bool,
        scale: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut list = col().key("list").size(200.0, 200.0);
        if s.use_growth {
            list = list.growth(crate::GrowthSpec::default());
        }
        list = list.children((0..70).map(|k| el().key(format!("r-{k}")).size(100.0, 12.0)));
        let mut root = col().key("root").size(300.0, 300.0).child(list);
        if (s.scale - 1.0).abs() > 1e-5 {
            root = root.child(el().key("scaled").size(40.0, 40.0).scale(s.scale));
        }
        root
    }

    let mut rt = Runtime::new(
        State { use_growth: false, scale: 1.0 },
        view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let n_nodes = rt.core().tree.nodes.len();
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
    let n_scaled = rt.core().tree.nodes.len();
    let scaled_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("scaled"))
        .expect("scaled node");
    let root_idx = 0;
    assert_eq!(rt.core().paint.drawn_scale.len(), n_scaled);
    assert!((rt.core().paint.drawn_scale_at(scaled_idx) - 0.5).abs() <= 1e-5);
    assert_eq!(rt.core().paint.drawn_scale_at(root_idx), 1.0);
    assert_eq!(rt.core().paint.row_dy.capacity(), 0);
    assert_eq!(rt.core().paint.row_h.capacity(), 0);
    assert_eq!(rt.core().paint.row_mask.capacity(), 0);

    // Return to unit scale + activate `GrowthSpec`: growth vecs materialize, `drawn_scale` clears.
    rt.update(|s, tx| {
        tx.instant();
        s.scale = 1.0;
        s.use_growth = true;
    });
    rt.frame(1.0 / 60.0);
    let n_growth = rt.core().tree.nodes.len();
    let list_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("list"))
        .expect("list node");
    assert!(rt.core().paint.drawn_scale.is_empty(), "drawn_scale stays empty on unscaled frame");
    assert_eq!(rt.core().paint.row_dy.len(), n_growth);
    assert_eq!(rt.core().paint.row_h.len(), n_growth);
    assert_eq!(rt.core().paint.row_mask.len(), n_growth);
    assert!(rt.core().paint.row_h_at(list_idx) >= 0.0, "growth stack publishes its row_h");
}