use super::*;

fn sib(old_idx: usize, old_start: f32, old_end: f32) -> SurvivingSibling {
    SurvivingSibling {
        old_idx,
        new_idx: old_idx,
        old_start,
        old_end,
        new_start: old_start,
        new_end: old_end,
        mid: 0.5 * (old_start + old_end),
    }
}

fn f32_eq(a: f32, b: f32) -> bool {
    (a.is_nan() && b.is_nan()) || a == b
}

fn sib_eq(a: Option<SurvivingSibling>, b: Option<SurvivingSibling>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.old_idx == b.old_idx
                && a.new_idx == b.new_idx
                && f32_eq(a.old_start, b.old_start)
                && f32_eq(a.old_end, b.old_end)
                && f32_eq(a.new_start, b.new_start)
                && f32_eq(a.new_end, b.new_end)
                && f32_eq(a.mid, b.mid)
        }
        _ => false,
    }
}

fn assert_parity(siblings: &[SurvivingSibling], queries: &[(usize, f32, f32)], label: &str) {
    let idx = SiblingIndex::new(siblings.to_vec());
    assert!(
        matches!(idx, SiblingIndex::Indexed { .. })
            || siblings.len() <= SIBLING_INDEX_THRESHOLD
            || !siblings.iter().all(|s| s.old_start.is_finite() && s.old_end.is_finite() && s.mid.is_finite()),
        "{label}: expected indexed variant for {} finite siblings",
        siblings.len(),
    );
    for &(oi, o_start, o_end) in queries {
        let o_mid = 0.5 * (o_start + o_end);
        for is_exiting in [false, true] {
            for reverse in [false, true] {
                let got = idx.neighbors(oi, o_start, o_mid, is_exiting, reverse);
                let want = SiblingIndex::scan(siblings, oi, o_start, o_mid, is_exiting, reverse);
                assert!(
                    sib_eq(got.0, want.0) && sib_eq(got.1, want.1),
                    "{label}: mismatch at oi={oi} [{o_start}, {o_end}] exiting={is_exiting} reverse={reverse}\n  got:  {got:?}\n  want: {want:?}",
                );
            }
        }
    }
}

#[test]
fn sibling_index_matches_linear_scan_for_sorted_and_reversed_rows() {
    let forward: Vec<_> = (0..32).map(|i| sib(i * 2, i as f32 * 24.0, (i as f32 + 1.0) * 24.0)).collect();
    let reversed: Vec<_> = (0..32)
        .map(|i| {
            let x = (31 - i) as f32 * 24.0;
            sib(i * 2, x, x + 24.0)
        })
        .collect();
    let queries: Vec<_> = [
        (0, -10.0, 0.0),
        (1, 0.0, 24.0),
        (15, 168.0, 192.0),
        (16, 192.0, 192.0),
        (31, 360.0 + 5e-5, 384.0 + 5e-5),
        (31, 360.0 + 2e-4, 384.0 + 2e-4),
        (65, 800.0, 824.0),
    ]
    .to_vec();
    assert_parity(&forward, &queries, "forward-32");
    assert_parity(&reversed, &queries, "reversed-32");
}

#[test]
fn sibling_index_matches_linear_scan_with_overlaps_ties_and_signed_zero() {
    // Wide spanning sibling (`[0, 500]`) whose midpoint sits strictly left of narrower siblings,
    // plus stacked zero-width ties and `-0.0` / `+0.0` intervals.
    let mut siblings = vec![
        sib(1, 0.0, 500.0),
        sib(2, -0.0, -0.0),
        sib(5, 0.0, 0.0),
        sib(8, -0.0, 0.0),
        sib(10, 100.0, 120.0),
        sib(14, 100.0, 120.0),
        sib(18, 100.0, 120.0),
        sib(12, 100.0, 120.0),
        sib(20, 220.0, 260.0),
        sib(22, 240.0, 240.0),
        sib(25, 240.0, 240.0),
        sib(28, 300.0, 400.0),
        sib(30, 320.0, 340.0),
        sib(32, 330.0, 330.0),
        sib(35, 350.0, 390.0),
        sib(40, 410.0, 420.0),
        sib(44, 410.0, 420.0),
        sib(48, 410.0, 420.0),
        sib(50, 450.0, 480.0),
        sib(55, 600.0, 620.0),
    ];
    let queries = vec![
        (0, -10.0, -5.0),
        (3, 0.0, 0.0),
        (4, -0.0, 0.0),
        (11, 100.0, 120.0),
        (14, 100.0, 120.0),
        (16, 100.0, 120.0),
        (16, 110.0, 110.0),
        (21, 240.0, 240.0),
        (24, 240.0, 240.0),
        (31, 330.0 - 1e-4, 330.0 - 1e-4),
        (31, 330.0 + 1e-4, 330.0 + 1e-4),
        (33, 330.0 + 1.5e-4, 330.0 + 1.5e-4),
        (42, 410.0, 420.0),
        (46, 410.0, 420.0),
        (52, 490.0, 510.0),
        (60, 700.0, 720.0),
        (5, f32::NAN, 10.0),
        (5, f32::INFINITY, f32::INFINITY),
    ];
    assert_parity(&siblings, &queries, "overlaps-and-ties");

    // Non-finite sibling cleanly falls back to `Linear`.
    siblings.push(sib(99, f32::NAN, 10.0));
    assert!(matches!(SiblingIndex::new(siblings.clone()), SiblingIndex::Linear(_)));
    assert_parity(&siblings, &queries, "non-finite-fallback");
}

#[test]
fn sibling_index_seeded_fuzz_parity_over_many_overlapping_layouts() {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next_u32 = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (state >> 32) as u32
    };
    for case in 0..80 {
        let count = 17 + (next_u32() as usize % 40);
        let mut siblings = Vec::with_capacity(count);
        for _ in 0..count {
            let old_idx = next_u32() as usize % 200;
            // Small integer grid forces frequent exact overlaps, midpoint ties, and `abs_diff` ties.
            let a = (next_u32() % 25) as f32 - 5.0;
            let len = (next_u32() % 12) as f32;
            siblings.push(sib(old_idx, a, a + len));
        }
        let mut queries = Vec::with_capacity(24);
        for _ in 0..24 {
            let oi = next_u32() as usize % 200;
            let a = (next_u32() % 27) as f32 - 6.0;
            let jitter = match next_u32() % 5 {
                0 => -2e-4,
                1 => -5e-5,
                2 => 0.0,
                3 => 5e-5,
                _ => 2e-4,
            };
            let len = (next_u32() % 10) as f32;
            queries.push((oi, a + jitter, a + len + jitter));
        }
        assert_parity(&siblings, &queries, &format!("fuzz-{case}"));
    }
}

#[test]
fn plan_hold_layout_collapses_matches_with_reentered_tail_sibling_and_many_siblings() {
    use crate::{col, el, row};
    struct State { drop_mid: bool, revive_tail: bool }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut r = row().key("strip").w(800.0).h(40.0);
        for i in 0..24 {
            if s.drop_mid && i == 12 {
                continue;
            }
            if !s.revive_tail && i == 13 {
                continue;
            }
            r = r.child(
                el().key(format!("c-{i}"))
                    .w(20.0)
                    .h(20.0)
                    .fill(Color::WHITE)
                    .transition(Transition::opacity().hold_layout()),
            );
        }
        col().w_full().h_full().child(r)
    }
    let mut rt = Runtime::new(State { drop_mid: false, revive_tail: true }, view, (800.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    // Start exiting sibling `c-13` so it sits in the `old_nodes[live_end..]` retained-exit tail.
    rt.update(|s, _| s.revive_tail = false);
    rt.frame(1.0 / 120.0);
    let c13_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("c-13")).expect("c-13 exiting");
    assert!(rt.tree.is_exiting(c13_idx), "c-13 should sit in retained-exit tail");
    let c13_id = rt.tree.node(c13_idx).id;
    assert!(matches!(rt.scene.phase(c13_id), Some(PresencePhase::Exiting { .. })));

    // Revive `c-13` while removing `c-12` in a 23-sibling flex strip (> 16 threshold).
    rt.update(|s, _| {
        s.revive_tail = true;
        s.drop_mid = true;
    });
    rt.frame(1.0 / 120.0);
    let c12 = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("c-12")).expect("c-12 exiting");
    assert!(c12.collapsing(), "c-12 should collapse between c-11 and revived c-13");
    assert!(rt.tree.exiting_boxes.contains_key(&c12.id), "collapsed exiting node must read from exiting_boxes");
    let c12_local = rt.node_local_of(c12);
    assert_eq!(c12_local.w, 0.0);
    // Seam should sit between `c-11`'s new right edge (12 * 20 = 240) and `c-13`'s new left edge (240).
    assert!((c12_local.x - 240.0).abs() < 0.5, "unexpected collapse seam: {}", c12_local.x);
}

#[test]
fn apply_reuses_shared_old_finder_across_two_out_of_step_commits() {
    use crate::{col, el};
    struct MoveState { order: Vec<u32>, wide: bool }
    fn move_view(s: &MoveState, _: &mut Cx<MoveState>) -> El {
        let w = if s.wide { 260.0 } else { 180.0 };
        col().w_full().h_full().child(
            col().key("held").w(w).h(400.0).hold_landing_width().children(s.order.iter().map(|&k| {
                el().key(format!("row-{k}")).w_full().h(30.0).fill(Color::WHITE)
            })),
        )
    }
    let mut rt = Runtime::new(MoveState { order: (0..12).collect(), wide: false }, move_view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    // Commit with hold_landing_width resize + offscreen unseen rows + reordered siblings exercises
    // landing_holds, unseen_before_and_after, and apply's main loop in the same commit.
    let before = rt.commit.apply_scratch.old_finder.map_builds();
    rt.update(|s, _| {
        s.order.reverse();
        s.wide = true;
    });
    rt.frame(1.0 / 120.0);
    let after1 = rt.commit.apply_scratch.old_finder.map_builds();
    assert!(after1 - before <= 1, "at most one Finder map build per commit, got {}", after1 - before);

    // Second out-of-step commit builds at most once more and clears `pruned` scratch.
    rt.update(|s, _| {
        s.order.rotate_left(3);
        s.wide = false;
    });
    rt.frame(1.0 / 120.0);
    let after2 = rt.commit.apply_scratch.old_finder.map_builds();
    assert!(after2 - after1 <= 1, "at most one Finder map build on second commit, got {}", after2 - after1);
    assert!(rt.commit.apply_scratch.pruned.is_empty(), "pruned scratch cleared after apply");
}

#[test]
fn replacing_long_list_indexes_old_finder_once() {
    use crate::{col, el};
    struct ListState { page: u32 }
    fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
        col().w_full().h_full().children((0..64u32).map(|k| {
            el().key(format!("p{}-row-{k}", s.page)).w_full().h(12.0).fill(Color::WHITE)
        }))
    }
    let mut rt = Runtime::new(ListState { page: 0 }, list_view, (300.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    let before = rt.commit.apply_scratch.old_finder.map_builds();
    rt.update(|s, _| s.page = 1);
    rt.frame(1.0 / 120.0);
    let after = rt.commit.apply_scratch.old_finder.map_builds();
    assert_eq!(after - before, 1, "replacing 64 rows should build the undo lookup map once");
}

#[test]
fn exit_delay_preserves_sizes_cold_alloc_memo_hold_layout_and_exit_slots() {
    use crate::{col, el};
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
        assert_eq!(std::mem::size_of::<Visual>(), 32, "Visual must remain 32 bytes");
    }
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");

    for bad in [0.0, -0.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let item = el().exit_delay(bad);
        assert!(item.vis.cold.is_empty(), "exit_delay({bad:?}) must not allocate VisualCold");
        assert_eq!(item.vis.exit_delay, 0.0);
    }
    let cleared = el().exit_delay(0.2).exit_delay(0.0);
    assert_eq!(cleared.vis.exit_delay, 0.0);

    let d0 = el().exit_delay(0.0);
    let d1a = el().exit_delay(0.1);
    let d1b = el().exit_delay(0.1);
    let d2 = el().exit_delay(0.2);
    assert!(memo_reuse::same_visual(&d1a.vis, &d1b.vis));
    assert!(!memo_reuse::same_visual(&d0.vis, &d1a.vis));
    assert!(!memo_reuse::same_visual(&d1a.vis, &d2.vis));

    // Under Transition::hold_layout, a delayed exit pops (keeps full height while waiting whole)
    // and preserves its sibling stacking slot (`exit_slots`) ahead of later siblings.
    struct HoldState {
        rows: Vec<&'static str>,
    }
    fn hold_view(s: &HoldState, _: &mut Cx<HoldState>) -> El {
        col().w_full().children(s.rows.iter().map(|&k| {
            el().key(k)
                .w_full()
                .h(44.0)
                .fill(Color::WHITE)
                .transition(Transition::opacity().hold_layout())
                .exit_delay(0.2)
        }))
    }
    let mut rt = Runtime::new(
        HoldState { rows: vec!["a", "b", "c"] },
        hold_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, _| s.rows.retain(|&k| k != "b"));
    rt.frame(1.0 / 60.0);

    let b = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("b")).expect("b waiting to exit");
    let c = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("c")).expect("c present");
    assert!(!b.collapsing(), "delayed exit under hold_layout must pop instead of squashing");
    assert_eq!(rt.tree.exit_slots.get(&b.id), Some(&c.id), "exit_slots preserves b before c");
    let (b_rect, b_op) = rt.presented("b").expect("b presented while waiting");
    assert!((b_rect[3] - 44.0).abs() < 0.01, "b keeps full 44 pt height while waiting: {b_rect:?}");
    assert_eq!(b_op, 1.0);
}

#[test]
fn immediate_cut_root_unmount_leaves_zero_zombie_nodes_and_cleans_hover_and_shadows() {
    use crate::{col, el, text};

    struct TabState {
        tab: u8,
        hovers: Vec<bool>,
    }

    fn tab_view(s: &TabState, _: &mut Cx<TabState>) -> El {
        let body = if s.tab == 0 {
            let mut panel = col().key("tab-0").w_full().child(
                el().key("hover-btn")
                    .size(120.0, 32.0)
                    .fill(Color::WHITE)
                    .on_hover_change(|st: &mut TabState, inside: bool, _| {
                        st.hovers.push(inside);
                    }),
            );
            for i in 0..12 {
                panel = panel.child(text(format!("tab0-row-{i}")).key(format!("t0-{i}")));
            }
            panel
        } else {
            let mut panel = col().key("tab-1").w_full();
            for i in 0..4 {
                panel = panel.child(text(format!("tab1-row-{i}")).key(format!("t1-{i}")));
            }
            panel
        };
        col().w_full().h_full().child(body)
    }

    let mut rt = Runtime::new(
        TabState { tab: 0, hovers: Vec::new() },
        tab_view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let tab0_id = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("tab-0"))
        .expect("tab-0 mounted")
        .id;

    let (hx, hy) = rt.find("hover-btn").expect("hover-btn laid out");
    rt.pointer_move(hx, hy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hovers, vec![true], "hover-btn entered");

    // Seed a retreating shadow on the cut root right before the cut commit so the hover frame
    // cannot retire it early, and assert the precondition before committing the cut.
    rt.motion.retreating_shadows.insert(
        tab0_id,
        vec![crate::runtime::motion::tracks::RetreatingShadow {
            slot: 0,
            alpha_cast: false,
            shadow: crate::el::Shadow {
                x: 0.0,
                y: 2.0,
                blur: 4.0,
                spread: 0.0,
                color: Color::BLACK,
                inset: false,
            },
        }],
    );
    assert!(
        !rt.motion.retreating_shadows.is_empty(),
        "retreating shadow precondition must hold right before cut commit",
    );

    // Instant tab swap unmounts the entire tab-0 subtree immediately.
    rt.state.tab = 1;
    let mut tx = rt.transaction();
    tx.instant();
    rt.commit(&tx);

    assert_eq!(
        rt.tree.live_len(),
        rt.tree.present_count(),
        "immediate cut-root unmount must leave zero exiting zombie slots",
    );
    assert!(!rt.tree.node_index.contains_key(&tab0_id), "cut root must not remain in node_index");
    assert!(!rt.scene.contains(tab0_id), "cut root must not remain in scene");
    assert!(
        rt.paint.layer_paint_order().is_empty(),
        "empty exiting tail must not trigger layer_paint_order rebuild",
    );
    assert!(
        rt.motion.retreating_shadows.is_empty(),
        "cut root retreating shadow must be removed on immediate unmount",
    );
    assert!(rt.commit.apply_scratch.pruned.is_empty(), "pruned scratch cleared after apply");

    // Next frame delivers the queued hover leave and keeps live_len() == present_count().
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hovers, vec![true, false], "hovered descendant under cut root must hear leave");
    assert_eq!(rt.tree.live_len(), rt.tree.present_count());
}

#[test]
fn scratch_exit_slots_preserves_chaining_across_sequential_and_multi_parent_deletions_and_trims_on_rest() {
    use crate::{col, el, row};

    struct ChurnState {
        left: Vec<(&'static str, i16)>,
        right: Vec<&'static str>,
    }
    fn churn_view(s: &ChurnState, _: &mut Cx<ChurnState>) -> El {
        let mk = |k: &'static str, order: i16| {
            let mut e = el()
                .key(k)
                .size(60.0, 20.0)
                .fill(Color::WHITE)
                .transition(Transition::opacity().hold_layout())
                .exit_delay(0.25);
            if order != 0 {
                e = e.paint_order(order);
            }
            e
        };
        row()
            .w_full()
            .h_full()
            .child(col().key("left").children(s.left.iter().map(|&(k, o)| mk(k, o))))
            .child(col().key("right").children(s.right.iter().map(|&k| mk(k, 0))))
    }

    let mut rt = Runtime::new(
        ChurnState {
            left: vec![("a", 0), ("b", 0), ("c", 0), ("d", 0), ("r1", 2), ("r2", 2)],
            right: vec!["x1", "x2", "x3"],
        },
        churn_view,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let id_of = |rt: &Runtime<ChurnState>, k: &str| {
        rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some(k)).unwrap().id
    };
    let (id_b, id_c, id_d, id_r1, id_r2, id_x1, id_x2) = (
        id_of(&rt, "b"),
        id_of(&rt, "c"),
        id_of(&rt, "d"),
        id_of(&rt, "r1"),
        id_of(&rt, "r2"),
        id_of(&rt, "x1"),
        id_of(&rt, "x2"),
    );

    // Step 1: single-parent deletion (b before c, plus ranked r1 before r2).
    rt.update(|s, _| s.left.retain(|&(k, _)| k != "b" && k != "r1"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.tree.exit_slots.get(&id_b), Some(&id_c));
    assert_eq!(rt.tree.exit_slots.get(&id_r1), Some(&id_r2));
    assert!(rt.commit.apply_scratch.exit_live_slots.is_empty());
    assert!(rt.commit.apply_scratch.exit_slots_prev.is_empty());
    assert!(rt.commit.apply_scratch.exit_slot_parents.is_empty());
    assert!(rt.commit.apply_scratch.exit_next_ranked.is_empty());

    // Step 2: overlapping multi-parent deletion while b & r1 are still exiting (c before d, x1 before x2).
    rt.update(|s, _| {
        s.left.retain(|&(k, _)| k != "c");
        s.right.retain(|&k| k != "x1");
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.tree.exit_slots.get(&id_b), Some(&id_c));
    assert_eq!(rt.tree.exit_slots.get(&id_c), Some(&id_d));
    assert_eq!(rt.tree.exit_slots.get(&id_r1), Some(&id_r2));
    assert_eq!(rt.tree.exit_slots.get(&id_x1), Some(&id_x2));
    assert!(rt.commit.apply_scratch.exit_slots_prev.capacity() > 0, "double-buffered prev map keeps capacity");
    assert!(rt.commit.apply_scratch.exit_live_slots.is_empty());
    assert!(rt.commit.apply_scratch.exit_slots_prev.is_empty());
    assert!(rt.commit.apply_scratch.exit_parent_map.is_empty());
    assert!(rt.commit.apply_scratch.exit_next_by_parent.is_empty());
    assert!(rt.commit.apply_scratch.estimated_bytes() > 0);

    // Step 3: settle all exits and verify rest() trims scratch cleanly.
    rt.update(|_, tx| tx.settle());
    rt.frame(1.0 / 60.0);
    rt.rest();
    assert!(rt.tree.exit_slots.is_empty());
    assert!(rt.commit.apply_scratch.exit_live_slots.capacity() <= 32);
    assert!(rt.commit.apply_scratch.exit_slots_prev.capacity() <= 32);
    assert!(rt.commit.apply_scratch.exit_slot_parents.capacity() <= 16);
    assert!(rt.commit.apply_scratch.exit_next_ranked.capacity() <= 16);
}
