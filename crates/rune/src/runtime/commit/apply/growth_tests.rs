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
            if !order.contains(&old) {
                while ni < new_ids.len() && new_ids[ni] != old {
                    if !order.contains(&new_ids[ni]) {
                        order.push(new_ids[ni]);
                    }
                    ni += 1;
                }
                order.push(old);
                ni += 1;
            }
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
    let outer_stack_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("outer-stack")).unwrap().id;
    let outer_row_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("outer-row")).unwrap();
    let outer_row_id = rt.tree.node(outer_row_idx).id;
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
    let outer_stack_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("outer-stack")).unwrap().id;
    let outer_row_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("outer-row")).unwrap();
    let outer_row_id = rt.tree.node(outer_row_idx).id;
    let (deficit, moving, _) = nested::compute_nested_growth_deficit_tree(
        &rt.tree,
        rt.tree.present_count(),
        rt.geom(),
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
    // Exact-settled growth rows elide `row_h` writes (`-1.0`, #10544) and keep their layout height.
    let row_h = rt.core().paint.row_h_at(outer_row_idx);
    let eff_h = if row_h >= 0.0 {
        row_h
    } else {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("outer-row")).unwrap().rect[3]
    };
    assert!(
        (eff_h - 200.0).abs() <= 1e-3,
        "outer row must stay 200.0 pt tall, got {eff_h} (row_h={row_h})",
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
    let outer_stack_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("outer-stack")).unwrap().id;
    let outer_row_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("outer-row")).unwrap().id;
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

#[test]
fn exiting_scroll_subtree_with_active_nested_growth_survives_layout_compaction_to_len_1() {
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el};

    struct State {
        show: bool,
        open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().w_full().h_full();
        if s.show {
            let fade = crate::Transition::opacity().springs(rune_motion::SpringPair {
                enter: Spring::new(0.6, 0.0),
                exit: Spring::new(0.6, 0.0),
            });
            let mut inner_fold = col()
                .key("inner-fold")
                .w_full()
                .fold_glide(Spring::new(0.40, 0.0))
                .child(el().key("hdr").w_full().h(24.0).fill(Color::WHITE));
            if s.open {
                inner_fold = inner_fold.child(el().key("body").w_full().h(80.0).fill(Color::WHITE));
            }
            let inner_stack = col()
                .key("inner-stack")
                .w_full()
                .growth(GrowthSpec::default())
                .child(inner_fold);
            let wrapper = col()
                .key("wrapper")
                .w_full()
                .child(el().key("lead").w_full().h(260.0).fill(Color::WHITE))
                .child(inner_stack);
            let vp = col()
                .key("vp")
                .size(300.0, 240.0)
                .scroll(ScrollSpec::stick_bottom())
                .child(wrapper);
            let screen = col()
                .key("screen")
                .w_full()
                .transition(fade)
                .children((0..400).map(|i| el().key(format!("f{i}")).size(4.0, 0.0)))
                .child(vp);
            root = root.child(screen);
        }
        root
    }

    let mut rt = Runtime::new(State { show: true, open: false }, view, (300.0, 240.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    rt.frame(0.0);

    let wrapper_before = rt.tree.find_slot(|n| n.key.as_deref() == Some("wrapper")).unwrap();
    let (deficit_before, moving_before, _) = nested::compute_nested_growth_deficit_tree(
        &rt.tree,
        rt.tree.present_count(),
        rt.geom(),
        &rt.commit.virtuals,
        &rt.motion,
        |nid| rt.core().is_exiting(nid),
        wrapper_before,
    );
    assert!(moving_before && (deficit_before - 80.0).abs() <= 1e-3, "expected +80 pt deficit before exit, got {deficit_before}");

    // Drop all 400+ nodes to a 1-node root mid-growth spring so LayoutStore compacts below
    // the retired scroll subtree's old SlotIds.
    rt.update(|s, tx| {
        s.show = false;
        tx.animated();
    });
    rt.frame(0.0);

    let present = rt.tree.present_count();
    assert_eq!(present, 1, "only root must remain mounted after removing fading screen");
    let vp_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("vp")).unwrap();
    let wrapper_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("wrapper")).unwrap();
    assert!(rt.tree.is_exiting(vp_idx) && rt.tree.is_exiting(wrapper_idx), "exiting scroll subtree must remain in exiting_slots");
    if rt.core().commit.layout.supports_subtree_layout() {
        // Under stable SlotIds, exiting slots stay pinned until `release_exiting_slots` on prune.
        assert!(
            rt.core().commit.layout.storage_stats().slot_capacity > wrapper_idx.max(vp_idx),
            "exiting slots must remain pinned while fading"
        );
    }
    let wrapper_node = rt.tree.node(wrapper_idx);
    assert!(
        rt.core().commit.layout.mounted_style(wrapper_node.id.0, wrapper_node.taffy).is_none(),
        "retired wrapper must not be mounted in Taffy after compaction"
    );
    assert!(crate::runtime::commit::apply::node_stacks_vertically(&rt.commit.layout, wrapper_node));

    let (deficit_after, moving_after, _) = nested::compute_nested_growth_deficit_tree(
        &rt.tree,
        present,
        rt.geom(),
        &rt.commit.virtuals,
        &rt.motion,
        |nid| rt.core().is_exiting(nid),
        wrapper_idx,
    );
    assert!(moving_after && (deficit_after - 80.0).abs() <= 1e-3, "expected exact +80 pt deficit after compaction, got {deficit_after}");
    let ov = rt.core().scroll_overflow(vp_idx);
    let layout_ov = rt.core().scroll_layout_overflow(vp_idx);
    assert!(
        ((layout_ov - ov) - deficit_after).abs() <= 1e-3,
        "scroll_overflow must preserve nested deficit without panicking: layout_ov={layout_ov}, ov={ov}, deficit={deficit_after}"
    );
    rt.frame(1.0 / 60.0);
    // Once exits finish and prune, `LayoutStore` compacts cleanly below 400.
    for _ in 0..360 {
        rt.frame(1.0 / 60.0);
        if !rt.tree.has_exiting() { break; }
    }
    assert!(!rt.tree.has_exiting());
    rt.rest();
    if rt.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt.core().commit.layout.storage_stats().slot_capacity < 400,
            "LayoutStore must compact once exiting nodes finish and prune"
        );
    }
}

#[test]
fn panel_switch_nested_outer_and_inner_growth_survives_slot_recycling_and_preserves_axis() {
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row};

    struct State {
        panel: u8,
        open: bool,
    }
    fn mk_stack(stack_key: &'static str, fold_key: &'static str, add_h: f32, open: bool) -> El {
        let mut fold = col()
            .key(fold_key)
            .w(120.0)
            .fold_glide(Spring::new(0.40, 0.0))
            .child(el().key("hdr").w_full().h(20.0).fill(Color::WHITE));
        if open {
            fold = fold.child(el().key("body").w_full().h(add_h).fill(Color::WHITE));
        }
        col().key(stack_key).w(120.0).growth(GrowthSpec::default()).child(fold)
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let content = match s.panel {
            0 => {
                let fade = crate::Transition::opacity().springs(rune_motion::SpringPair {
                    enter: Spring::new(0.6, 0.0),
                    exit: Spring::new(0.6, 0.0),
                });
                let v_wrap = col()
                    .key("v-wrap")
                    .w_full()
                    .child(mk_stack("s1", "f1", 60.0, s.open))
                    .child(mk_stack("s2", "f2", 40.0, s.open));
                let h_wrap = row()
                    .key("h-wrap")
                    .w_full()
                    .child(mk_stack("s3", "f3", 50.0, s.open))
                    .child(el().key("tall-sib").w(120.0).h(120.0).fill(Color::WHITE));
                let outer_row = col().key("outer-row").w_full().child(v_wrap).child(h_wrap);
                let outer_stack = col()
                    .key("outer-stack")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .child(outer_row);
                col()
                    .key("panel-a")
                    .w_full()
                    .transition(fade)
                    .child(outer_stack)
                    .children((0..380).map(|i| el().key(format!("pa{i}")).size(4.0, 0.0)))
            }
            1 => row()
                .key("panel-b")
                .w_full()
                .children((0..360).map(|i| row().key(format!("pb{i}")).size(10.0, 1.0))),
            _ => row()
                .key("panel-c")
                .w_full()
                .children((0..420).map(|i| row().key(format!("pc{i}")).size(10.0, 1.0))),
        };
        col()
            .key("vp")
            .size(300.0, 260.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(content)
    }

    let mut rt = Runtime::new(State { panel: 0, open: false }, view, (300.0, 260.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    rt.frame(0.0);

    // Switch panel A (~400 nodes) -> panel B (360 horizontal rows, keeping live*3 > 1024 and
    // peak 400 + 361 <= 1024 so active compaction does not clear the free list after freeing panel A's slots) ->
    // panel C (420 horizontal rows, guaranteeing panel A's retired `col()` SlotIds are recycled
    // by live `row()` nodes under both LayoutStore and baseline-taffy while panel A still fades).
    for next_panel in [1u8, 2] {
        rt.update(|s, tx| {
            s.panel = next_panel;
            tx.animated();
        });
        rt.frame(0.0);
    }

    let present = rt.tree.present_count();
    let v_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("v-wrap")).unwrap();
    let h_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("h-wrap")).unwrap();
    let outer_row_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("outer-row")).unwrap();
    assert!(rt.tree.is_exiting(v_idx) && rt.tree.is_exiting(h_idx) && rt.tree.is_exiting(outer_row_idx));

    let v_node = rt.tree.node(v_idx);
    let h_node = rt.tree.node(h_idx);
    assert!(rt.core().commit.layout.mounted_style(v_node.id.0, v_node.taffy).is_none());
    assert!(rt.core().commit.layout.mounted_style(h_node.id.0, h_node.taffy).is_none());
    // Under stable SlotIds, no live present node may reuse `v-wrap`'s pinned SlotId while exiting.
    assert!(
        rt.tree.iter_present_nodes().all(|n| n.taffy != v_node.taffy),
        "live nodes must not steal an actively exiting node's pinned SlotId"
    );
    assert!(
        rt.tree.iter_present_nodes().all(|n| n.taffy != h_node.taffy),
        "live nodes must not steal an actively exiting h-wrap's pinned SlotId"
    );
    assert!(nested::node_stacks_vertically(&rt.commit.layout, v_node), "retired col() must preserve vertical axis despite row() slot recycling");
    assert!(nested::node_stacks_forward_vertically(&rt.commit.layout, v_node), "retired col() must preserve forward-vertical axis");
    assert!(!nested::node_stacks_vertically(&rt.commit.layout, h_node), "retired row() must preserve horizontal axis");

    let (v_def, v_mv, _) = nested::compute_nested_growth_deficit_tree(
        &rt.tree, present, rt.geom(), &rt.commit.virtuals, &rt.motion, |nid| rt.core().is_exiting(nid), v_idx,
    );
    let (h_def, h_mv, _) = nested::compute_nested_growth_deficit_tree(
        &rt.tree, present, rt.geom(), &rt.commit.virtuals, &rt.motion, |nid| rt.core().is_exiting(nid), h_idx,
    );
    let (outer_def, _, _) = nested::compute_nested_growth_deficit_tree(
        &rt.tree, present, rt.geom(), &rt.commit.virtuals, &rt.motion, |nid| rt.core().is_exiting(nid), outer_row_idx,
    );
    assert!(v_mv && (v_def - 100.0).abs() <= 1e-3, "retired col() must sum 60+40=100, not horizontal max 60, got {v_def}");
    assert!(h_mv && h_def.abs() <= 1e-3, "retired row() must cap parallel deficit at 0, got {h_def}");
    assert!((outer_def - 100.0).abs() <= 1e-3, "outer-row must preserve exact 100 pt deficit, got {outer_def}");
    rt.frame(1.0 / 60.0);
}

#[test]
fn nested_growth_deficit_exact_after_rest_trim_and_release_hidden_zero_capacity() {
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row};

    struct State {
        open: bool,
    }
    fn mk_stack(stack_key: &'static str, fold_key: &'static str, add_h: f32, open: bool) -> El {
        let mut fold = col()
            .key(fold_key)
            .w(120.0)
            .fold_glide(Spring::new(0.40, 0.0))
            .child(el().key("hdr").w_full().h(20.0).fill(Color::WHITE));
        if open {
            fold = fold.child(el().key("body").w_full().h(add_h).fill(Color::WHITE));
        }
        col().key(stack_key).w(120.0).growth(GrowthSpec::default()).child(fold)
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let v_wrap = col()
            .key("v-wrap")
            .w_full()
            .child(mk_stack("s1", "f1", 60.0, s.open))
            .child(mk_stack("s2", "f2", 40.0, s.open));
        let h_wrap = row()
            .key("h-wrap")
            .w_full()
            .child(mk_stack("s3", "f3", 80.0, s.open))
            .child(el().key("mid-sib").w(120.0).h(60.0).fill(Color::WHITE));
        let wrapper = col().key("wrapper").w_full().child(v_wrap).child(h_wrap);
        col()
            .key("vp")
            .size(300.0, 260.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(wrapper)
    }

    let mut rt = Runtime::new(State { open: false }, view, (300.0, 260.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    rt.frame(0.0);

    let vp_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("vp")).unwrap();
    let v_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("v-wrap")).unwrap();
    let h_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("h-wrap")).unwrap();
    let measure = |rt: &Runtime<State>| {
        let present = rt.tree.present_count();
        let v = nested::compute_nested_growth_deficit_tree(
            &rt.tree, present, rt.geom(), &rt.commit.virtuals, &rt.motion, |nid| rt.core().is_exiting(nid), v_idx,
        ).0;
        let h = nested::compute_nested_growth_deficit_tree(
            &rt.tree, present, rt.geom(), &rt.commit.virtuals, &rt.motion, |nid| rt.core().is_exiting(nid), h_idx,
        ).0;
        (v, h)
    };

    let (v0, h0) = measure(&rt);
    assert!((v0 - 100.0).abs() <= 1e-3 && (h0 - 40.0).abs() <= 1e-3, "initial deficits mismatch: v={v0}, h={h0}");

    rt.core_mut().trim_unused();
    let (v_trim, h_trim) = measure(&rt);
    assert!((v_trim - v0).abs() <= 1e-6 && (h_trim - h0).abs() <= 1e-6, "post-trim deficits drifted: ({v_trim}, {h_trim})");

    rt.core_mut().rest();
    let (v_rest, h_rest) = measure(&rt);
    assert!((v_rest - v0).abs() <= 1e-6 && (h_rest - h0).abs() <= 1e-6, "post-rest deficits drifted: ({v_rest}, {h_rest})");

    rt.core_mut().release_hidden();
    assert_eq!(rt.core().commit.layout.storage_stats().slot_capacity, 0, "release_hidden must reset layout to zero capacity");
    assert!(rt.core().commit.layout.mounted_style(rt.tree.node(v_idx).id.0, rt.tree.node(v_idx).taffy).is_none());
    assert!(rt.core().commit.layout.mounted_style(rt.tree.node(h_idx).id.0, rt.tree.node(h_idx).taffy).is_none());
    let (v_rel, h_rel) = measure(&rt);
    assert!((v_rel - v0).abs() <= 1e-6 && (h_rel - h0).abs() <= 1e-6, "post-release_hidden deficits drifted: ({v_rel}, {h_rel})");
    let _ = rt.core().scroll_overflow(vp_idx);
}

#[test]
fn live_root_nested_growth_deficit_ignores_retired_tail_nodes() {
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el};

    struct State {
        show_fading: bool,
        open: bool,
    }
    fn mk_stack(stack_key: &'static str, fold_key: &'static str, add_h: f32, open: bool) -> El {
        let mut fold = col()
            .key(fold_key)
            .w_full()
            .fold_glide(Spring::new(0.40, 0.0))
            .child(el().key("hdr").w_full().h(20.0).fill(Color::WHITE));
        if open {
            fold = fold.child(el().key("body").w_full().h(add_h).fill(Color::WHITE));
        }
        col().key(stack_key).w_full().growth(GrowthSpec::default()).child(fold)
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut live_wrap = col()
            .key("live-wrap")
            .w_full()
            .child(mk_stack("live-stack", "live-fold", 30.0, s.open));
        if s.show_fading {
            let fade = crate::Transition::opacity().springs(rune_motion::SpringPair {
                enter: Spring::new(0.6, 0.0),
                exit: Spring::new(0.6, 0.0),
            });
            live_wrap = live_wrap.child(
                col()
                    .key("fading-branch")
                    .w_full()
                    .transition(fade)
                    .child(mk_stack("retired-stack", "retired-fold", 80.0, s.open)),
            );
        }
        col()
            .key("vp")
            .size(300.0, 260.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(live_wrap)
    }

    let mut rt = Runtime::new(State { show_fading: true, open: false }, view, (300.0, 260.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.show_fading = false;
        tx.animated();
    });
    rt.frame(0.0);

    let present = rt.tree.present_count();
    let live_wrap_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("live-wrap")).unwrap();
    let fading_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("fading-branch")).unwrap();
    let retired_stack_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("retired-stack")).unwrap();
    assert!(rt.tree.is_present(live_wrap_idx), "live-wrap must remain in mounted prefix");
    assert!(rt.tree.is_exiting(fading_idx) && rt.tree.is_exiting(retired_stack_idx), "fading subtree must sit in retired tail");
    assert_eq!(rt.tree.node(fading_idx).parent(), Some(live_wrap_idx));

    // Even with `is_exiting = |_| false`, live-root clamping to `present_len` must exclude the
    // retired tail (`+80 pt`) and report only the live child stack (`+30 pt`).
    let (live_only, _, _) = nested::compute_nested_growth_deficit_tree(
        &rt.tree, present, rt.geom(), &rt.commit.virtuals, &rt.motion, |_| false, live_wrap_idx,
    );
    assert!((live_only - 30.0).abs() <= 1e-3, "live root must ignore retired tail nodes, got {live_only}");

    let (unclamped, _, _) = nested::compute_nested_growth_deficit_tree(
        &rt.tree, rt.tree.live_len(), rt.geom(), &rt.commit.virtuals, &rt.motion, |_| false, live_wrap_idx,
    );
    assert!((unclamped - 110.0).abs() <= 1e-3, "unclamped control must see retired tail under live-wrap, got {unclamped}");

    let (retired_own, _, _) = nested::compute_nested_growth_deficit_tree(
        &rt.tree, present, rt.geom(), &rt.commit.virtuals, &rt.motion, |_| false, retired_stack_idx,
    );
    assert!((retired_own - 80.0).abs() <= 1e-3, "retired root must still scan its own retired subtree, got {retired_own}");
}

#[test]
fn assume_old_present_drew_nothing_and_reenter_unseen_row_work_with_exiting_growth_rows() {
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, Transition, col, el, text};
    const ROW_FILL: Color = Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 };
    struct State {
        rows: Vec<u32>,
        badge: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let fade = Transition::opacity().springs(rune_motion::SpringPair {
            enter: Spring::new(0.4, 0.0),
            exit: Spring::new(0.4, 0.0),
        });
        col()
            .key("root")
            .size(300.0, 200.0)
            .child(text(format!("badge {}", s.badge)).key("badge").h(20.0))
            .child(
                col()
                    .key("vp")
                    .size(300.0, 180.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        col()
                            .key("list")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtualize(30.0)
                            .children(s.rows.iter().map(|&id| {
                                el().key(format!("r{id}"))
                                    .w_full()
                                    .h(30.0)
                                    .fill(ROW_FILL)
                                    .transition(fade)
                                    .child(text(format!("Row {id}")))
                            })),
                    ),
            )
    }

    let mut rt = Runtime::new(
        State { rows: (0..40).collect(), badge: 0 },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }

    let list_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("list")).unwrap().id;
    let r1_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("r1")).unwrap().id;
    // Collect two mounted offscreen overscan rows that drew nothing last frame:
    // one to remove on a non-replacing churn commit, one to re-enter on a view-replacing filter.
    let mut dn = Vec::new();
    rt.core().drew_nothing_into(&mut dn);
    let offscreen: Vec<(NodeId, u32)> = rt
        .tree
        .walk_nodes()
        .filter(|&(i, n)| {
            dn.get(i).copied().unwrap_or(false)
                && n.key.as_deref().is_some_and(|k| k.starts_with('r'))
        })
        .map(|(_, n)| (n.id, n.key.as_deref().unwrap()[1..].parse::<u32>().unwrap()))
        .collect();
    assert!(offscreen.len() >= 2, "expected at least 2 mounted offscreen overscan rows, got {offscreen:?}");
    let (off_drop_id, off_drop_num) = offscreen[0];
    let (off_keep_id, off_keep_num) = offscreen[1];

    // 1. Non-replacing churn: remove visible r1 and unseen offscreen row.
    rt.update(|s, tx| {
        s.rows.retain(|&id| id != 1 && id != off_drop_num);
        tx.animated();
    });
    rt.frame(1.0 / 60.0);

    assert!(!rt.scene.exiting().is_empty(), "visible removed row r1 must keep scene.exiting() non-empty");
    let stack = rt.motion.stacks.get(&list_id).expect("growth stack present");
    assert!(stack.closing.contains_key(&r1_id), "visible leaving row r1 must enter stack.closing");
    assert!(
        !stack.closing.contains_key(&off_drop_id),
        "unseen offscreen leaving row must not hold closing space via drew_nothing"
    );
    assert_eq!(
        rt.core().commit.apply_scratch.unseen_ids.capacity(),
        0,
        "non-replaced churn commit must never allocate unseen_ids HashSet"
    );

    // 2. Follow-up commit while scene.exiting() is active exercises assume_old_present on staying spans.
    rt.update(|s, tx| {
        s.badge = 1;
        tx.animated();
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.scene.exiting().is_empty(), "exit still active across follow-up commit");
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert_eq!(rt.core().commit.apply_scratch.unseen_ids.capacity(), 0);

    // 3. View-replacing filter drops every visible row while keeping mounted unseen row `off_keep_num`:
    // `any_replaced` populates `unseen_ids` and `reenter_unseen_row` transitions `off_keep_id` to Entering.
    assert_eq!(rt.scene.phase(off_keep_id), Some(PresencePhase::Present));
    rt.update(|s, tx| {
        s.rows = (off_keep_num..40).collect();
        tx.animated();
    });
    rt.frame(1.0 / 60.0);
    assert!(
        matches!(rt.scene.phase(off_keep_id), Some(PresencePhase::Entering)),
        "surviving previously-unseen row must re-enter as Entering on replaced_view(), got {:?}",
        rt.scene.phase(off_keep_id)
    );
    assert!(
        rt.core().commit.apply_scratch.entering_ids.contains(&off_keep_id),
        "re-entered row must be tracked in entering_ids"
    );
}

#[test]
fn merge_growth_order_keeps_closing_row_in_place_after_upward_reorder() {
    let ids = |xs: &[u64]| xs.iter().copied().map(NodeId).collect::<Vec<_>>();
    let mut order = Vec::new();
    let mut order_seen = HashSet::default();
    let mut check = |label: &str,
                     old_raw: &[u64],
                     new_raw: &[u64],
                     kept_raw: &[u64],
                     want_raw: &[u64],
                     want_prev: &[(u64, Option<u64>)]| {
        let old_order = ids(old_raw);
        let new_ids = ids(new_raw);
        let new_set: HashSet<NodeId> = new_ids.iter().copied().collect();
        let keep_set: HashSet<NodeId> = kept_raw.iter().copied().map(NodeId).collect();
        let mut seen_prev = Vec::new();
        merge_growth_order(&old_order, &new_ids, &new_set, &mut order, &mut order_seen, |id, prev| {
            seen_prev.push((id, prev));
            keep_set.contains(&id)
        });
        let want = ids(want_raw);
        let want_prev: Vec<_> = want_prev.iter().map(|&(id, prev)| (NodeId(id), prev.map(NodeId))).collect();
        assert_eq!(order, want, "{label}");
        assert_eq!(seen_prev, want_prev, "{label}: on_removed predecessor");
        assert_eq!(naive_merge(&old_order, &new_ids, &keep_set), want, "{label}: naive oracle");
        assert!(order_seen.is_empty(), "{label}: scratch set cleared");
    };
    check("below threshold: upward swap before removed row", &[1, 2, 3, 4], &[2, 1, 4], &[3], &[2, 1, 3, 4], &[(3, Some(1))]);
    check("below threshold: interleaved upward reorder", &[1, 3, 2, 4], &[2, 1, 4], &[3], &[2, 1, 3, 4], &[(3, Some(1))]);
    check("boundary (old + new == 8) with duplicate in new_ids", &[1, 2, 3, 4], &[2, 1, 2, 4], &[3], &[2, 1, 3, 4], &[(3, Some(1))]);
    check("above threshold (> 8): upward swap before removed row", &[1, 2, 3, 4, 5], &[2, 1, 4, 5], &[3], &[2, 1, 3, 4, 5], &[(3, Some(1))]);
    check("above threshold (> 8): interleaved with two removed rows", &[1, 3, 2, 5, 4, 6], &[2, 1, 4, 6], &[3, 5], &[2, 1, 3, 5, 4, 6], &[(3, Some(1)), (5, Some(3))]);
}

#[test]
fn growth_stack_upward_reorder_with_removal_keeps_closing_gap_above_tail_rows() {
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, Transition, col, el};
    use rune_motion::SpringPair;

    struct State {
        rows: Vec<u32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let fade = Transition::opacity().springs(SpringPair {
            enter: Spring::new(0.4, 0.0),
            exit: Spring::new(0.4, 0.0),
        });
        col().key("root").size(300.0, 240.0).child(
            col().key("list").w_full().growth(GrowthSpec::default()).children(s.rows.iter().map(|&id| {
                el().key(format!("r{id}")).w_full().h(30.0).fill(Color::WHITE).transition(fade)
            })),
        )
    }

    let mut rt = Runtime::new(State { rows: vec![1, 2, 3, 4, 5] }, view, (300.0, 240.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    let key_id = |rt: &Runtime<State>, k: &str| {
        rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some(k)).unwrap().id
    };
    let list_id = key_id(&rt, "list");
    let [r1, r2, r3, r4, r5] = ["r1", "r2", "r3", "r4", "r5"].map(|k| key_id(&rt, k));

    rt.update(|s, tx| {
        s.rows = vec![2, 1, 4, 5];
        tx.animated();
    });
    rt.frame(1.0 / 60.0);

    let motion = &rt.core().motion;
    let stack = motion.stacks.get(&list_id).expect("growth stack present");
    assert!(stack.closing.contains_key(&r3), "removed row r3 must stay in stack.closing");
    assert_eq!(stack.order, [r2, r1, r3, r4, r5], "closing row r3 must remain above tail rows");
    let top = |id| stack.presented_row_top(&stack.order, &motion.grows, id).expect("row in stack order");
    assert!((top(r1) - 30.0).abs() <= 1e-3, "expected r1 at y=30, got {}", top(r1));
    assert!((top(r3) - 60.0).abs() <= 1e-3, "expected closing r3 at y=60, got {}", top(r3));
    assert!((top(r4) - 90.0).abs() <= 1e-3, "expected tail r4 below closing r3 at y=90, got {}", top(r4));
    assert!((top(r5) - 120.0).abs() <= 1e-3, "expected tail r5 at y=120, got {}", top(r5));
}
