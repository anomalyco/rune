//! Unit tests for growth-stack row order merging and end-riding predicates.
use super::*;
use crate::growth::{FoldGlide, GrowTrack};
use rune_motion::Spring;

fn naive_merge(old_order: &[NodeId], new_ids: &[NodeId], keep_removed: &HashSet<NodeId>) -> Vec<NodeId> {
    let new_set: HashSet<NodeId> = new_ids.iter().copied().collect();
    let mut order = Vec::new();
    let mut ni = 0;
    for &old in old_order {
        if new_set.contains(&old) {
            while ni < new_ids.len() && new_ids[ni] != old {
                if !order.contains(&new_ids[ni]) {
                    order.push(new_ids[ni]);
                }
                ni += 1;
            }
            if !order.contains(&old) {
                order.push(old);
            }
            ni += 1;
        } else if keep_removed.contains(&old) {
            order.push(old);
        }
    }
    for &id in &new_ids[ni.min(new_ids.len())..] {
        if !order.contains(&id) {
            order.push(id);
        }
    }
    order
}

#[test]
fn a_streaming_or_paced_row_never_rides_the_end() {
    let fold = Some((FoldGlide { spring: Spring::new(0.18, 0.0), feather: None }, 900.0));
    let mut g = GrowTrack::settled(640.0);
    g.set_kind(false, true, fold);
    g.retarget(120.0);
    g.hide_above(12.0);
    assert!(g.lift() > 0.0 && rides_from_end(&g), "a lifted fold does ride the end");
    g.set_kind(true, false, fold);
    assert!(g.lift() > 0.0 && !rides_from_end(&g), "a streaming row keeps its lift but never rides the end: {g:?}");
    g.set_kind(false, true, fold);
    assert!(g.paced() && !rides_from_end(&g), "a row still climbing off its stream never rides the end");
}

#[test]
fn merge_growth_order_matches_linear_dedupe_across_threshold() {
    let ids = |xs: &[u64]| xs.iter().copied().map(NodeId).collect::<Vec<_>>();
    let cases: Vec<(Vec<NodeId>, Vec<NodeId>, Vec<NodeId>)> = vec![
        // Empty / small (<= ORDER_SET_THRESHOLD)
        (ids(&[]), ids(&[1, 2, 1, 3]), ids(&[])),
        (ids(&[1, 2, 3, 4]), ids(&[4, 2, 5, 1]), ids(&[3])),
        // Boundary (old + new == 8 vs 9)
        (ids(&[1, 2, 3, 4]), ids(&[3, 1, 5, 4]), ids(&[2])),
        (ids(&[1, 2, 3, 4, 5]), ids(&[4, 2, 6, 1]), ids(&[3, 5])),
        // Duplicate leaving rows, duplicate new rows, and interleaved reorders (> threshold)
        (
            ids(&[10, 20, 30, 30, 40, 50, 60, 70]),
            ids(&[99, 60, 20, 20, 88, 10, 40, 77, 10]),
            ids(&[30, 70]),
        ),
        // Large reversed & interleaved stack with partial removals
        (
            (0u64..120).map(NodeId).collect(),
            (0u64..120).rev().filter(|x| x % 3 != 0).chain(200..240).map(NodeId).collect(),
            (0u64..120).filter(|x| x % 6 == 0).map(NodeId).collect(),
        ),
    ];
    let mut order = Vec::new();
    let mut order_seen = HashSet::default();
    for (old_order, new_ids, kept) in cases {
        let new_set: HashSet<NodeId> = new_ids.iter().copied().collect();
        let keep_set: HashSet<NodeId> = kept.iter().copied().collect();
        let expected = naive_merge(&old_order, &new_ids, &keep_set);
        merge_growth_order(&old_order, &new_ids, &new_set, &mut order, &mut order_seen, |id, _| {
            keep_set.contains(&id)
        });
        assert_eq!(order, expected, "mismatch for old={} new={}", old_order.len(), new_ids.len());
        assert!(order_seen.is_empty(), "scratch set cleared after merge");
    }
}

#[test]
fn causal_pinned_deltas_walk_order_top_to_bottom_across_grow_and_close() {
    let upper = NodeId(1);
    let mid = NodeId(2);
    let lower_closing = NodeId(3);
    let order = [upper, mid, lower_closing];
    // Push lower_closing BEFORE upper (as `merge_growth_order` does before the surviving rows loop).
    let deltas = [(lower_closing, -20.0), (upper, 20.0)];
    let mut pinned_after = HashMap::default();
    let (mut spare, mut avail) = (0.0_f64, 5.0_f64);

    apply_causal_pinned_deltas(&order, &deltas, &mut pinned_after, &mut spare, &mut avail);

    assert_eq!(pinned_after.get(&upper).copied(), Some(20.0), "upper row must record full +20 pt causal prefix");
    assert_eq!(pinned_after.get(&lower_closing).copied(), Some(-20.0), "lower closing row cancels against post-upper avail=25 pt");
    assert!((avail - 5.0).abs() < 1e-9 && spare == 0.0, "final overflow budget preserved");
    let prefix_at_mid = pinned_after.get(&upper).copied().unwrap_or(0.0);
    let prefix_after_lower = prefix_at_mid + pinned_after.get(&lower_closing).copied().unwrap_or(0.0);
    assert_eq!(prefix_at_mid, 20.0);
    assert_eq!(prefix_after_lower, 0.0);
}

#[test]
fn bottom_up_nested_growth_delegation_keeps_outer_row_settled_and_tracks_deficit() {
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el};

    struct State {
        open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut inner_fold = col()
            .key("inner-fold")
            .w_full()
            .fold_glide(Spring::new(0.20, 0.0))
            .child(el().key("hdr").w_full().h(24.0).fill(Color::WHITE));
        if s.open {
            inner_fold = inner_fold.child(el().key("body").w_full().h(64.0).fill(Color::WHITE));
        }
        let inner_stack = col()
            .key("inner-stack")
            .w_full()
            .growth(GrowthSpec::default())
            .child(inner_fold)
            .child(el().key("sib").w_full().h(28.0).fill(Color::WHITE));
        let outer_stack = col()
            .key("outer-stack")
            .w_full()
            .growth(GrowthSpec::default())
            .child(el().key("lead").w_full().h(300.0).fill(Color::WHITE))
            .child(col().key("outer-row").w_full().child(inner_stack));
        col()
            .key("vp")
            .size(300.0, 240.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(outer_stack)
    }

    let mut rt = Runtime::new(State { open: false }, view, (300.0, 240.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    // Open inner fold: outer-row delegates the +64 pt deficit to inner-stack instead of starting
    // its own spring or feather clip.
    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    rt.frame(0.0);
    let outer_stack_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("outer-stack")).unwrap().id;
    let outer_row_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("outer-row")).unwrap();
    let outer_row_id = rt.tree.nodes[outer_row_idx].id;
    let outer_g = rt.core().motion.grows.get(&outer_row_id).copied().unwrap();
    let outer_stack = rt.core().motion.stacks.get(&outer_stack_id).unwrap();
    let deficit_open = outer_stack.nested_deficits.get(&outer_row_id).copied().unwrap_or(0.0);
    assert!(!outer_g.moving(), "outer row track must stay settled while inner fold opens: {outer_g:?}");
    assert!((deficit_open - 64.0).abs() <= 1e-3, "expected +64 pt nested deficit at dt=0, got {deficit_open}");
    assert!(
        rt.core().paint.row_mask_at(outer_row_idx) < 0.0,
        "delegating outer row must not clip/feather stationary siblings"
    );
    assert!(
        (rt.core().paint.row_h_at(outer_row_idx) - 52.0).abs() <= 1e-3,
        "outer row presented height must stay 52.0 at dt=0, got {}",
        rt.core().paint.row_h_at(outer_row_idx)
    );

    // Settle open, then close: outer row delegates the -64 pt closing deficit cleanly too.
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
        if !rt.animating {
            break;
        }
    }
    assert!(
        rt.core().motion.stacks.get(&outer_stack_id).unwrap().nested_deficits.is_empty(),
        "nested_deficits must clear once inner fold settles"
    );

    rt.update(|s, tx| {
        s.open = false;
        tx.animated();
    });
    rt.frame(0.0);
    let outer_g_close = rt.core().motion.grows.get(&outer_row_id).copied().unwrap();
    let deficit_close = rt.core().motion.stacks.get(&outer_stack_id).unwrap()
        .nested_deficits.get(&outer_row_id).copied().unwrap_or(0.0);
    assert!(!outer_g_close.moving(), "outer row track must stay settled while inner fold closes");
    assert!((deficit_close + 64.0).abs() <= 1e-3, "expected -64 pt closing deficit at dt=0, got {deficit_close}");
    assert!(
        rt.core().paint.row_mask_at(outer_row_idx) < 0.0,
        "delegating outer row must not clip stationary sibling during close"
    );
}

#[test]
fn parallel_horizontal_container_caps_nested_deficit_by_tallest_sibling() {
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row};

    struct State {
        open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut inner_fold = col()
            .key("inner-fold")
            .w(120.0)
            .fold_glide(Spring::new(0.20, 0.0))
            .child(el().key("hdr").w_full().h(20.0).fill(Color::WHITE));
        if s.open {
            inner_fold = inner_fold.child(el().key("body").w_full().h(80.0).fill(Color::WHITE));
        }
        let inner_stack = col()
            .key("inner-stack")
            .w(120.0)
            .growth(GrowthSpec::default())
            .child(inner_fold);
        // Side-by-side in a horizontal row: growing 100 pt inner stack beside a stationary
        // 200 pt sibling. Opening the inner stack must yield 0.0 nested deficit on the outer row.
        let split_row = row()
            .key("outer-row")
            .w_full()
            .child(inner_stack)
            .child(el().key("tall-sib").w(120.0).h(200.0).fill(Color::WHITE));
        let outer = col()
            .key("outer-stack")
            .w_full()
            .growth(GrowthSpec::default())
            .child(el().key("lead").w_full().h(260.0).fill(Color::WHITE))
            .child(split_row);
        col()
            .key("vp")
            .size(300.0, 260.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(outer)
    }

    let mut rt = Runtime::new(State { open: false }, view, (300.0, 260.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    rt.frame(0.0);
    let outer_stack_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("outer-stack")).unwrap().id;
    let outer_row_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("outer-row")).unwrap();
    let outer_row_id = rt.tree.nodes[outer_row_idx].id;
    let (deficit, moving, _) = nested::compute_nested_growth_deficit(
        &rt.tree.nodes,
        &rt.commit.layout,
        &rt.commit.virtuals,
        &rt.motion,
        |nid| rt.core().is_exiting(nid),
        outer_row_idx,
    );
    assert!(moving, "inner stack must still report moving while opening");
    assert_eq!(deficit, 0.0, "100 pt growing stack beside 200 pt sibling must yield 0.0 deficit");
    assert!(
        !rt.core().motion.stacks.get(&outer_stack_id).unwrap().nested_deficits.contains_key(&outer_row_id),
        "zero parallel deficit must not populate nested_deficits"
    );
    assert!(
        (rt.core().paint.row_h_at(outer_row_idx) - 200.0).abs() <= 1e-3,
        "outer row must stay 200.0 pt tall, got {}",
        rt.core().paint.row_h_at(outer_row_idx)
    );
}

#[test]
fn removing_concurrently_growing_row_with_nested_deficit_freezes_at_presented_during_exit_hold() {
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el};

    struct State {
        present: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut outer = col()
            .key("outer-stack")
            .w_full()
            .growth(GrowthSpec::default())
            .child(el().key("lead").w_full().h(260.0).fill(Color::WHITE));
        if s.present {
            outer = outer.child(el().key("outer-row").w_full().h(180.0).fill(Color::WHITE));
        }
        col()
            .key("vp")
            .size(300.0, 260.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(outer)
    }

    let mut rt = Runtime::new(State { present: true }, view, (300.0, 260.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    // Seed concurrent own growth (h=160 -> target=180, v=50) plus delegated nested deficit=60
    // so presented height is 160 - 60 = 100 pt right before removal.
    let outer_stack_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("outer-stack")).unwrap().id;
    let outer_row_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("outer-row")).unwrap().id;
    {
        let core = rt.core_mut();
        let g = core.motion.grows.get_mut(&outer_row_id).unwrap();
        g.set_exact_h(160.0);
        g.target = 180.0;
        g.v = 50.0;
        core.motion.stacks.get_mut(&outer_stack_id).unwrap().nested_deficits.insert(outer_row_id, 60.0);
    }

    // Remove the row with an animated commit (triggers 150 ms exit hold before closing to 0).
    rt.update(|s, tx| {
        s.present = false;
        tx.animated();
    });
    rt.frame(0.0);

    let g0 = rt.core().motion.grows.get(&outer_row_id).copied().unwrap();
    assert!((g0.h - 100.0).abs() <= 1e-4, "must freeze h at presented 100.0, got {}", g0.h);
    assert!((g0.target - 100.0).abs() <= 1e-4, "must freeze target at presented 100.0, got {}", g0.target);
    assert_eq!(g0.v, 0.0, "must zero spring velocity during exit hold");
    assert!(
        !rt.core().motion.stacks.get(&outer_stack_id).unwrap().nested_deficits.contains_key(&outer_row_id),
        "delegated deficit must be removed when entering exit hold"
    );

    // Step through the 150 ms exit hold (8 frames at 60 Hz = 133 ms < 150 ms): height must stay
    // frozen at 100.0 instead of growing toward stale 120.0.
    for f in 1..=8 {
        rt.frame(1.0 / 60.0);
        let g = rt.core().motion.grows.get(&outer_row_id).copied().unwrap();
        assert!(
            (g.h - 100.0).abs() <= 1e-3,
            "hold frame {f}: exiting row drifted from frozen 100.0 to {}",
            g.h
        );
    }

    // Past the 150 ms hold, closing retargets to 0 and shrinks strictly below 100.0.
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }
    let g_closing = rt.core().motion.grows.get(&outer_row_id).copied().unwrap();
    assert!(g_closing.target == 0.0 && g_closing.h < 99.5, "expected closing after hold, got {g_closing:?}");
}