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
