use crate::el::{Align, Side};
use crate::runtime::types::Node;
use crate::{Color, Cx, El, Env, Runtime, Transition, col, el};
use rune_motion::Curve;

/// Distinct-width overlapping quads (`scale == 1.0`, `Transition::opacity()`) emitted in paint
/// order as `(width as u32)` so tests assert the exact GPU instance order directly.
fn quad_widths<S: 'static>(rt: &Runtime<S>) -> Vec<u32> {
    rt.core()
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Rect))
        .map(|i| i.rect[2].round() as u32)
        .collect()
}

fn box_el(key: &'static str, w: f32) -> El {
    el().key(key)
        .absolute(0.0, 0.0)
        .size(w, 40.0)
        .fill(Color::WHITE)
        .transition(Transition::opacity())
        .transition_motion(Curve::linear(0.05), Curve::linear(0.5))
}

#[test]
fn exiting_first_and_middle_sibling_paints_before_later_siblings_and_after_parent() {
    #[derive(Clone, Copy)]
    struct S {
        a: bool,
        b: bool,
        c: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut group = col().key("group").size(100.0, 100.0);
        if s.a {
            group = group.child(box_el("a", 40.0));
        }
        if s.b {
            group = group.child(box_el("b", 41.0));
        }
        if s.c {
            group = group.child(box_el("c", 42.0));
        }
        col()
            .size(120.0, 120.0)
            .child(group)
            .child(box_el("after", 43.0))
    }

    // 1. Removing index 0 (`a`) keeps `a` painting before `b`, `c`, and `after`.
    let mut rt = Runtime::new(S { a: true, b: true, c: true }, view, (120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.1);
    assert_eq!(quad_widths(&rt), vec![40, 41, 42, 43]);
    assert!(rt.core().paint.layer_paint_order().is_empty(), "steady state uses storage order");
    assert!(rt.core().tree.exit_slots.is_empty());

    rt.update(|s, _| s.a = false);
    rt.frame(0.0);
    rt.frame(0.05);
    assert_eq!(quad_widths(&rt), vec![40, 41, 42, 43], "exiting index 0 must stay under later siblings");
    assert_eq!(
        rt.element_at(10.0, 10.0).and_then(|p| p.key().map(str::to_owned)),
        Some("after".into()),
    );
    rt.frame(0.6);
    assert_eq!(quad_widths(&rt), vec![41, 42, 43]);
    assert!(rt.core().paint.layer_paint_order().is_empty(), "post-exit returns to storage order");
    assert!(rt.core().tree.exit_slots.is_empty());

    // 2. Removing middle sibling (`b`) keeps `b` between `a` and `c` (and before `after`).
    let mut rt2 = Runtime::new(S { a: true, b: true, c: true }, view, (120.0, 120.0), Env::new(true, 1.0));
    rt2.frame(0.0);
    rt2.frame(0.1);
    rt2.update(|s, _| s.b = false);
    rt2.frame(0.0);
    rt2.frame(0.05);
    assert_eq!(quad_widths(&rt2), vec![40, 41, 42, 43], "exiting middle sibling must stay between a and c");
    rt2.frame(0.6);
    assert_eq!(quad_widths(&rt2), vec![40, 42, 43]);
    assert!(rt2.core().paint.layer_paint_order().is_empty());
    assert!(rt2.core().tree.exit_slots.is_empty());
}

#[test]
fn exiting_last_sibling_paints_after_earlier_siblings_and_before_elements_after_parent() {
    struct S {
        c: bool,
        with_after: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut group = col()
            .key("group")
            .size(100.0, 100.0)
            .child(box_el("a", 40.0))
            .child(box_el("b", 41.0));
        if s.c {
            group = group.child(box_el("c", 42.0));
        }
        let mut root = col().size(120.0, 120.0).child(group);
        if s.with_after {
            root = root.child(box_el("after", 43.0));
        }
        root
    }

    // With `after` following `group`, exiting last child `c` paints after `a`/`b` and BEFORE `after`.
    let mut rt = Runtime::new(S { c: true, with_after: true }, view, (120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.1);
    rt.update(|s, _| s.c = false);
    rt.frame(0.0);
    rt.frame(0.05);
    assert_eq!(quad_widths(&rt), vec![40, 41, 42, 43], "exiting last child must paint before sibling after parent");
    rt.frame(0.6);
    assert_eq!(quad_widths(&rt), vec![40, 41, 43]);
    assert!(rt.core().paint.layer_paint_order().is_empty());

    // Without anything after `group`, storage order already places `c` last: fast path stays active.
    let mut flat = Runtime::new(S { c: true, with_after: false }, view, (120.0, 120.0), Env::new(true, 1.0));
    flat.frame(0.0);
    flat.frame(0.1);
    flat.update(|s, _| s.c = false);
    flat.frame(0.0);
    flat.frame(0.05);
    assert_eq!(quad_widths(&flat), vec![40, 41, 42]);
    assert!(flat.core().paint.layer_paint_order().is_empty());
}

#[test]
fn consecutive_exiting_siblings_preserve_relative_order_small_and_bulk() {
    struct S {
        show_mid: bool,
        count: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(200.0, 200.0).child(box_el("first", 10.0));
        if s.show_mid {
            for k in 0..s.count {
                let key = format!("m{k}");
                root = root.child(
                    el().key(key)
                        .absolute(0.0, 0.0)
                        .size(20.0 + k as f32, 40.0)
                        .fill(Color::WHITE)
                        .transition(Transition::opacity())
                        .transition_motion(Curve::linear(0.05), Curve::linear(0.5)),
                );
            }
        }
        root.child(box_el("last", 99.0))
    }

    // Small consecutive batch (<= 8 -> inline `move_before` path) and bulk batch (> 8 -> O(1) `prev` path).
    for count in [3usize, 12usize] {
        let mut rt = Runtime::new(S { show_mid: true, count }, view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(0.1);
        let mut expected = vec![10u32];
        expected.extend((0..count).map(|k| 20 + k as u32));
        expected.push(99);
        assert_eq!(quad_widths(&rt), expected);

        rt.update(|s, _| s.show_mid = false);
        rt.frame(0.0);
        rt.frame(0.05);
        assert_eq!(quad_widths(&rt), expected, "count={count}: consecutive exiting siblings lost order");

        rt.frame(0.6);
        assert_eq!(quad_widths(&rt), vec![10, 99]);
        assert!(rt.core().paint.layer_paint_order().is_empty());
        assert!(rt.core().tree.exit_slots.is_empty());
    }
}

#[test]
fn chained_removal_of_anchor_sibling_keeps_earlier_exit_before_next_survivor() {
    struct S {
        b: bool,
        c: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(120.0, 120.0).child(box_el("a", 40.0));
        if s.b {
            root = root.child(
                el().key("b")
                    .absolute(0.0, 0.0)
                    .size(41.0, 40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::opacity())
                    .transition_motion(Curve::linear(0.05), Curve::linear(0.8)),
            );
        }
        if s.c {
            root = root.child(
                el().key("c")
                    .absolute(0.0, 0.0)
                    .size(42.0, 40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::opacity())
                    .transition_motion(Curve::linear(0.05), Curve::linear(0.12)),
            );
        }
        root.child(box_el("d", 43.0))
    }

    let mut rt = Runtime::new(S { b: true, c: true }, view, (120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.1);
    assert_eq!(quad_widths(&rt), vec![40, 41, 42, 43]);

    // Commit 1: `b` exits (anchored before `c`).
    rt.update(|s, _| s.b = false);
    rt.frame(0.0);
    rt.frame(0.05);
    assert_eq!(quad_widths(&rt), vec![40, 41, 42, 43]);

    // Commit 2: anchor `c` also exits (anchored before `d`), while `b` is still exiting.
    rt.update(|s, _| s.c = false);
    rt.frame(0.0);
    rt.frame(0.04);
    assert_eq!(quad_widths(&rt), vec![40, 41, 42, 43], "b must remain before c and both before d");

    // Step past `c`'s shorter exit so `c` prunes while `b` is still exiting: `b` forwards to `d`.
    rt.frame(0.15);
    assert_eq!(quad_widths(&rt), vec![40, 41, 43], "after anchor c prunes, b must still paint before d");

    // Step past `b`'s exit: everything settles back to storage order.
    rt.frame(0.8);
    assert_eq!(quad_widths(&rt), vec![40, 43]);
    assert!(rt.core().paint.layer_paint_order().is_empty());
    assert!(rt.core().tree.exit_slots.is_empty());
}

#[test]
fn ranks_raised_sticky_anchored_and_isolated_layers_composite_cleanly() {
    // 1. Explicit `paint_order`: `c.paint_order(-1)` stays under both `a` and exiting `b`, while
    //    `b` still anchors before `d` (rank 0).
    struct RankState {
        b: bool,
    }
    fn rank_view(s: &RankState, _: &mut Cx<RankState>) -> El {
        let mut root = col().size(120.0, 120.0).child(box_el("a", 40.0));
        if s.b {
            root = root.child(box_el("b", 41.0));
        }
        root.child(box_el("c", 42.0).paint_order(-1))
            .child(box_el("d", 43.0))
    }
    let mut rt = Runtime::new(RankState { b: true }, rank_view, (120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.1);
    assert_eq!(quad_widths(&rt), vec![42, 40, 41, 43]);
    rt.update(|s, _| s.b = false);
    rt.frame(0.0);
    rt.frame(0.05);
    assert_eq!(quad_widths(&rt), vec![42, 40, 41, 43], "paint_order(-1) stays under and b stays before d");

    // 2. Sticky header, `.raise()`, and anchored overlay all paint above exiting `b`, while `b`
    //    stays before normal sibling `d`.
    fn layer_view(s: &RankState, _: &mut Cx<RankState>) -> El {
        let mut root = col().size(120.0, 120.0).child(box_el("a", 40.0));
        if s.b {
            root = root.child(box_el("b", 41.0));
        }
        root.child(box_el("sticky", 42.0).sticky_top(0.0))
            .child(box_el("d", 43.0))
            .child(
                el().key("tip")
                    .size(44.0, 40.0)
                    .fill(Color::WHITE)
                    .anchored("a", Side::Bottom, Align::Start, 0.0),
            )
            .child(box_el("raised", 45.0).raise())
    }
    let mut rt2 = Runtime::new(RankState { b: true }, layer_view, (120.0, 120.0), Env::new(true, 1.0));
    rt2.frame(0.0);
    rt2.frame(0.1);
    let before = quad_widths(&rt2);
    assert_eq!(before, vec![40, 41, 43, 42, 44, 45]);
    rt2.update(|s, _| s.b = false);
    rt2.frame(0.0);
    rt2.frame(0.05);
    assert_eq!(quad_widths(&rt2), before, "exiting sibling must respect sticky, overlay, and raise passes");

    // 3. Isolated layer parent (`clip_rounded` + `opacity`) keeps exiting child in slot and passes
    //    strict `PaintKeep` parity across exit and unmount.
    fn isolated_view(s: &RankState, _: &mut Cx<RankState>) -> El {
        let mut group = col()
            .key("iso")
            .size(100.0, 100.0)
            .clip_rounded(8.0)
            .opacity(0.8)
            .child(box_el("a", 40.0));
        if s.b {
            group = group.child(box_el("b", 41.0));
        }
        group = group.child(box_el("c", 42.0));
        col().size(120.0, 120.0).child(group).child(box_el("after", 43.0))
    }
    let mut rt3 = Runtime::new(RankState { b: true }, isolated_view, (120.0, 120.0), Env::new(true, 1.0));
    rt3.set_paint_keep_strict(true);
    rt3.frame(0.0);
    rt3.frame(0.1);
    rt3.update(|s, _| s.b = false);
    rt3.frame(0.0);
    for f in 0..45 {
        rt3.frame(1.0 / 60.0);
        if f < 25 {
            assert_eq!(quad_widths(&rt3), vec![40, 41, 42, 43], "frame {f}: isolated layer order");
        }
        assert_eq!(rt3.paint_keep_mismatches(), 0, "frame {f}: PaintKeep mismatch");
    }
    assert_eq!(quad_widths(&rt3), vec![40, 42, 43]);
    assert!(rt3.core().paint.layer_paint_order().is_empty());
}

#[test]
fn exit_order_preserves_struct_size_budgets() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert!(std::mem::size_of::<Node>() <= 104);
    }
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn compact_trim_after_commit_refreshes_layer_order_during_exit_transition() {
    #[derive(Clone, Copy)]
    struct State {
        bulk: usize,
        survivors: usize,
        show_exit: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(200.0, 200.0);
        for i in 0..s.bulk {
            root = root.child(
                el().key(format!("bulk-{i}"))
                    .absolute(0.0, 500.0)
                    .size(2.0, 2.0)
                    .transition(Transition::none()),
            );
        }
        if s.show_exit {
            root = root.child(box_el("panel", 50.0));
        }
        for i in 0..s.survivors {
            let node = if i == 0 {
                el().key("keep-0")
                    .absolute(60.0, 0.0)
                    .size(10.0, 10.0)
                    .fill(Color::WHITE)
                    .transition(Transition::none())
            } else {
                el().key(format!("keep-{i}"))
                    .absolute(0.0, 500.0)
                    .size(2.0, 2.0)
                    .transition(Transition::none())
            };
            root = root.child(node);
        }
        root
    }

    let mut rt = Runtime::new(
        State { bulk: 240, survivors: 180, show_exit: true },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.1);

    let cap = rt.core().commit.layout.storage_stats().slot_capacity;
    let target_resident = (cap * 7) / 24;
    assert!(
        cap > target_resident * 3 && cap < target_resident * 4,
        "expected {cap} inside (3*{target_resident}, 4*{target_resident})"
    );
    let target_survivors = target_resident - 2; // root + exiting panel
    assert!(target_survivors <= 180 && target_survivors >= 1);

    let keep0_before = rt
        .core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some("keep-0"))
        .expect("keep-0 slot");
    let keep0_id = rt.core().tree.node(keep0_before).id;
    let slot_cap_before = rt.core().tree.slot_cap();

    rt.update(|s, _| {
        s.bulk = 0;
        s.survivors = target_survivors;
        s.show_exit = false;
    });
    rt.frame(0.0);

    let core = rt.core();
    assert_eq!(core.tree.live_len(), target_resident);
    assert_eq!(core.tree.exiting_count(), 1, "only panel exit transition should be running");
    assert!(core.tree.slot_cap() < slot_cap_before, "TrimAfterCommit should shrink slot_cap");
    let keep0_after = core.tree.slot_of_id(keep0_id).expect("keep-0 slot after compact");
    assert!(keep0_after < keep0_before, "TrimAfterCommit should relocate surviving slot down");
    assert!(
        core.paint.layer_paint_order().iter().all(|&s| core.tree.is_alive(s as usize)),
        "layer_paint_order must contain only live slots after TrimAfterCommit"
    );
    assert!(!core.instances.is_empty());

    for f in 0..45 {
        rt.frame(1.0 / 60.0);
        let core = rt.core();
        assert!(
            core.paint.layer_paint_order().iter().all(|&s| core.tree.is_alive(s as usize)),
            "frame {f}: stale slot in layer_paint_order"
        );
        assert!(!core.instances.is_empty(), "frame {f}: expected painted instances");
    }
    assert_eq!(rt.core().tree.exiting_count(), 0);
}

#[test]
fn compact_trim_at_rest_remaps_built_buffers_layer_order_and_sticky() {
    use crate::ScrollSpec;
    use crate::runtime::commit::compact::CompactMode;

    #[derive(Clone, Copy)]
    struct State {
        bulk: usize,
        rows: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(200.0, 200.0);
        for i in 0..s.bulk {
            root = root.child(el().key(format!("bulk-{i}")).size(1.0, 1.0));
        }
        let mut list = col()
            .w_full()
            .child(el().key("hdr").w_full().h(30.0).fill(Color::WHITE).sticky_top(0.0));
        for i in 0..s.rows {
            list = list.child(el().key(format!("row-{i}")).w_full().h(40.0).fill(Color::WHITE));
        }
        list = list.child(el().key("footer").w_full().h(20.0).sticky_bottom(0.0));
        root.child(
            col()
                .key("vp")
                .size(200.0, 120.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
        .child(el().key("raised").size(20.0, 20.0).fill(Color::WHITE).raise())
    }

    let mut rt = Runtime::new(
        State { bulk: 180, rows: 220 },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 120.0));
    rt.frame(1.0 / 60.0);

    let cap = rt.core().commit.layout.storage_stats().slot_capacity;
    let target_resident = (cap * 5) / 12;
    assert!(
        cap > target_resident * 2 && cap < target_resident * 3,
        "expected {cap} inside (2*{target_resident}, 3*{target_resident})"
    );
    let target_rows = target_resident - 6; // root, vp, list, hdr, footer, raised
    assert!(target_rows <= 220 && target_rows >= 10);

    rt.update(|s, tx| {
        s.bulk = 0;
        s.rows = target_rows;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    let (
        vp_path,
        hdr_id,
        slot_cap_before,
        hdr_before,
        hdr_drawn,
        hdr_seen,
        hdr_stuck,
        hdr_inh_xy,
        hdr_sid,
        cover_before,
    ) = {
        let core = rt.core();
        let vp_slot = core.tree.find_slot(|n| n.key.as_deref() == Some("vp")).expect("vp slot");
        let vp_path = core.tree.node(vp_slot).path.as_str().to_owned();
        let hdr_before = core.tree.find_slot(|n| n.key.as_deref() == Some("hdr")).expect("hdr slot");
        let hdr_id = core.tree.node(hdr_before).id;
        assert!(core.tree.built);
        assert!(!core.commit.layout.needs_compact());
        assert!(core.commit.layout.needs_compact_at_rest());
        assert!(!core.paint.layer_paint_order().is_empty());
        assert!(core.scroll.stuck[hdr_before][1] > 0.0, "hdr must be stuck before TrimAtRest");
        let inh = core.paint.inh_scratch[hdr_before];
        (
            vp_path.clone(),
            hdr_id,
            core.tree.slot_cap(),
            hdr_before,
            core.paint.drawn[hdr_before],
            core.paint.seen().get(hdr_before).copied(),
            core.scroll.stuck[hdr_before],
            (inh.dx, inh.dy, inh.clip_id),
            core.paint.spatial.cur_node_sid.get(hdr_before).copied(),
            core.stuck_cover(&vp_path, None, "row-1"),
        )
    };

    rt.core_mut().compact_layout_and_tree(CompactMode::TrimAtRest);

    {
        let core = rt.core();
        let new_cap = core.tree.slot_cap();
        assert!(new_cap < slot_cap_before, "TrimAtRest should shrink slot_cap");
        assert!(core.tree.built);
        assert_eq!(core.tree.built_slot_cap(), new_cap);
        assert!(!core.tree.built_compacted());
        assert_eq!(core.paint.drawn.len(), new_cap);
        assert_eq!(core.paint.inh_scratch.len(), new_cap);
        assert_eq!(core.paint.seen().len(), new_cap);
        assert_eq!(core.scroll.stuck.len(), new_cap);
        assert!(
            core.paint.layer_paint_order().iter().all(|&s| core.tree.is_alive(s as usize)),
            "layer_paint_order must contain only live slots after TrimAtRest"
        );
        assert!(
            core.paint.lifted_anchors.iter().all(|&s| core.tree.is_alive(s as usize)),
            "lifted_anchors must contain only live slots after TrimAtRest"
        );
        assert!(
            (0..new_cap).filter(|&s| !core.tree.is_alive(s)).all(|s| core.scroll.stuck[s] == [0.0; 2]),
            "dead slots in scroll.stuck must be cleared"
        );
        let hdr_after = core.tree.slot_of_id(hdr_id).expect("hdr slot after TrimAtRest");
        assert!(hdr_after < hdr_before, "hdr slot should relocate down");
        assert_eq!(core.paint.drawn[hdr_after], hdr_drawn);
        assert_eq!(core.paint.seen().get(hdr_after).copied(), hdr_seen);
        assert_eq!(core.scroll.stuck[hdr_after], hdr_stuck);
        let inh_after = core.paint.inh_scratch[hdr_after];
        assert_eq!((inh_after.dx, inh_after.dy, inh_after.clip_id), hdr_inh_xy);
        if !core.paint.spatial.cur_node_sid.is_empty() {
            assert_eq!(core.paint.spatial.cur_node_sid.len(), new_cap);
            assert_eq!(core.paint.spatial.cur_node_sid[hdr_after], hdr_sid.unwrap_or(0));
        }
        assert_eq!(core.stuck_cover(&vp_path, None, "row-1"), cover_before);
    }

    let scaled = rt.paint_at_scale(2.0).expect("paint_at_scale after TrimAtRest");
    assert!(!scaled.instances.is_empty());
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().instances.is_empty());
}

#[test]
fn paint_at_scale_handles_sparse_slots_after_prune_exited() {
    #[derive(Clone, Copy)]
    struct State {
        show_first: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(120.0, 120.0);
        if s.show_first {
            root = root.child(box_el("gone", 40.0));
        }
        root.child(
            el().key("stay")
                .absolute(50.0, 0.0)
                .size(40.0, 40.0)
                .fill(Color::WHITE),
        )
    }

    let mut rt = Runtime::new(State { show_first: true }, view, (120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.1);
    rt.update(|s, _| s.show_first = false);
    rt.frame(0.0);
    for _ in 0..45 {
        rt.frame(1.0 / 60.0);
    }

    let core = rt.core();
    assert_eq!(core.tree.exiting_count(), 0);
    assert!(core.tree.built);
    assert!(core.paint.layer_paint_order().is_empty());
    assert!(
        core.tree.slot_cap() > core.tree.live_len(),
        "expected sparse dead slot hole after prune_exited"
    );
    let live_instances = core.instances.len();
    assert!(live_instances > 0);

    let scaled = rt.paint_at_scale(2.0).expect("paint_at_scale across sparse hole");
    assert_eq!(scaled.instances.len(), live_instances);
}

#[test]
fn compact_trim_at_rest_invalidates_active_opacity_cycle_and_remaps_pixel_probes() {
    use crate::runtime::commit::compact::CompactMode;
    use rune_runtime_paint::runtime::paint_probe::PaintProbeCoreExt as _;

    #[derive(Clone, Copy)]
    struct State {
        bulk: usize,
        keep: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(200.0, 200.0);
        for i in 0..s.bulk {
            root = root.child(
                el().key(format!("bulk-{i}"))
                    .absolute(0.0, 500.0)
                    .size(1.0, 1.0)
                    .transition(Transition::none()),
            );
        }
        for i in 0..s.keep {
            root = root.child(
                el().key(format!("keep-{i}"))
                    .absolute(0.0, 500.0)
                    .size(1.0, 1.0)
                    .transition(Transition::none()),
            );
        }
        root.child(
            el().key("dot")
                .absolute(10.0, 10.0)
                .size(10.0, 10.0)
                .fill(Color::WHITE)
                .a11y_hidden()
                .transition(Transition::none())
                .cycle(crate::Cycle {
                    period: 1.0,
                    phase: 0.0,
                    stops: &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)],
                    still: 0.5,
                    fps: crate::Cycle::DISPLAY_RATE,
                }),
        )
    }

    let mut rt = Runtime::new(
        State { bulk: 180, keep: 220 },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.wall_start = Some(crate::time::now());
    rt.core_mut().enable_paint_rank();
    assert!(rt.frame(0.0));
    rt.core_mut()
        .loop_step(1.0 / 60.0)
        .unwrap_or_else(|why| panic!("cycle should step before trim: {why}"));

    let cap = rt.core().commit.layout.storage_stats().slot_capacity;
    let target_resident = (cap * 5) / 12;
    assert!(
        cap > target_resident * 2 && cap < target_resident * 3,
        "expected {cap} inside (2*{target_resident}, 3*{target_resident})"
    );
    let target_keep = target_resident - 2; // root + dot
    assert!(target_keep <= 220 && target_keep >= 1);

    rt.update(|s, tx| {
        s.bulk = 0;
        s.keep = target_keep;
        tx.instant();
    });
    assert!(rt.frame(1.0 / 60.0));

    let dot_before = rt
        .core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some("dot"))
        .expect("dot slot");
    let dot_id = rt.core().tree.node(dot_before).id;
    let dot_path = rt.core().tree.node(dot_before).path.as_str().to_owned();
    assert!(rt.core().commit.layout.needs_compact_at_rest());
    assert!(!rt.core().commit.layout.needs_compact());
    rt.core_mut()
        .loop_step(1.0 / 60.0)
        .unwrap_or_else(|why| panic!("cycle should step right before TrimAtRest: {why}"));
    let probe_before = rt
        .core()
        .paints()
        .get(&(dot_path.clone(), false))
        .and_then(|p| p.exact_px);
    assert!(probe_before.is_some(), "expected pixel probe recorded for dot before TrimAtRest");

    rt.core_mut().compact_layout_and_tree(CompactMode::TrimAtRest);

    let new_cap = rt.core().tree.slot_cap();
    let dot_after = rt.core().tree.slot_of_id(dot_id).expect("dot slot after TrimAtRest");
    assert!(
        dot_after < dot_before && dot_before >= new_cap,
        "old dot slot {dot_before} must be OOB after compacting to {new_cap} (new={dot_after})"
    );
    let probe_after = rt
        .core()
        .paints()
        .get(&(dot_path, false))
        .and_then(|p| p.exact_px);
    assert_eq!(probe_after, probe_before, "pixel probe must follow compacted dot slot");

    assert!(
        rt.core_mut().loop_step(1.0 / 60.0).is_err(),
        "loop_step must refuse after TrimAtRest invalidates cycle slots"
    );

    assert!(rt.frame(1.0 / 60.0));
    rt.core_mut()
        .loop_step(1.0 / 60.0)
        .unwrap_or_else(|why| panic!("cycle should resume after rebuild: {why}"));
    assert!(!rt.core().instances.is_empty());
}

#[test]
fn raised_siblings_stack_and_hit_test_in_tree_order_when_earlier_mounts_later() {
    struct S {
        show_first: bool,
        with_trailing_plain: bool,
        pressed: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(120.0, 120.0);
        if s.show_first {
            root = root.child(
                box_el("first", 50.0)
                    .raise()
                    .on_press(|s: &mut S| s.pressed.push("first")),
            );
        }
        root = root.child(
            box_el("second", 60.0)
                .raise()
                .on_press(|s: &mut S| s.pressed.push("second")),
        );
        if s.with_trailing_plain {
            root = root.child(
                box_el("plain", 70.0).on_press(|s: &mut S| s.pressed.push("plain")),
            );
        }
        root
    }

    for with_trailing_plain in [false, true] {
        let mut rt = Runtime::new(
            S { show_first: false, with_trailing_plain, pressed: Vec::new() },
            view,
            (120.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(0.1);

        // Mount `first` earlier in tree order after `second` already owns a lower stable SlotId.
        rt.update(|s, tx| {
            s.show_first = true;
            tx.instant();
        });
        rt.frame(0.0);

        let first_slot = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("first")).expect("first slot");
        let second_slot = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("second")).expect("second slot");
        assert!(
            first_slot > second_slot,
            "expected later-mounted earlier sibling to hold a higher slot ({first_slot} vs {second_slot})"
        );

        let expected_widths = if with_trailing_plain { vec![70, 50, 60] } else { vec![50, 60] };
        assert_eq!(quad_widths(&rt), expected_widths, "with_trailing_plain={with_trailing_plain}");
        assert_eq!(
            rt.core().paint.layer_paint_order().is_empty(),
            !with_trailing_plain,
            "with_trailing_plain={with_trailing_plain}"
        );
        assert_eq!(
            rt.element_at(10.0, 10.0).and_then(|p| p.key().map(str::to_owned)),
            Some("second".into()),
            "with_trailing_plain={with_trailing_plain}"
        );
        let top_keys: Vec<String> = rt
            .elements_at(10.0, 10.0)
            .into_iter()
            .filter_map(|p| p.key().map(str::to_owned))
            .collect();
        let expected_keys: Vec<String> = if with_trailing_plain {
            vec!["second".into(), "first".into(), "plain".into()]
        } else {
            vec!["second".into(), "first".into()]
        };
        assert_eq!(top_keys, expected_keys, "with_trailing_plain={with_trailing_plain}");

        rt.pointer_move(10.0, 10.0);
        rt.pointer_down(10.0, 10.0);
        rt.pointer_up(10.0, 10.0);
        rt.frame(0.0);
        assert_eq!(rt.state.pressed, vec!["second"], "with_trailing_plain={with_trailing_plain}");

        // While exiting, `first` stays beneath `second` in its placed exit slot rather than
        // jumping above `second` from the exiting tail.
        rt.update(|s, _| s.show_first = false);
        rt.frame(0.0);
        rt.frame(0.05);
        assert_eq!(quad_widths(&rt), expected_widths, "exiting with_trailing_plain={with_trailing_plain}");
    }
}

#[test]
fn raised_children_inside_lifted_anchor_keep_tree_order_when_earlier_mounts_later() {
    struct S {
        show_first: bool,
        pressed: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut tip = el()
            .key("tip")
            .size(80.0, 60.0)
            .fill(Color::WHITE)
            .transition(Transition::none())
            .anchored("anc", Side::Bottom, Align::Start, 0.0);
        if s.show_first {
            tip = tip.child(
                el().key("first")
                    .absolute(0.0, 0.0)
                    .size(50.0, 40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::none())
                    .raise()
                    .on_press(|s: &mut S| s.pressed.push("first")),
            );
        }
        tip = tip.child(
            el().key("second")
                .absolute(0.0, 0.0)
                .size(60.0, 40.0)
                .fill(Color::WHITE)
                .transition(Transition::none())
                .raise()
                .on_press(|s: &mut S| s.pressed.push("second")),
        );
        // Place `tip` before `anc` so `tip` is lifted after `anc`, forcing its raised children to
        // be bumped past their lifted ancestor in `update_layer_paint_order`.
        col()
            .size(120.0, 120.0)
            .child(tip)
            .child(
                el().key("anc")
                    .absolute(0.0, 0.0)
                    .size(40.0, 20.0)
                    .fill(Color::WHITE)
                    .transition(Transition::none()),
            )
    }

    let mut rt = Runtime::new(
        S { show_first: false, pressed: Vec::new() },
        view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    rt.update(|s, tx| {
        s.show_first = true;
        tx.instant();
    });
    rt.frame(0.0);

    let first_slot = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("first")).expect("first slot");
    let second_slot = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("second")).expect("second slot");
    assert!(
        first_slot > second_slot,
        "expected later-mounted earlier child to hold a higher slot ({first_slot} vs {second_slot})"
    );
    assert!(rt.core().paint.has_lifted_anchors(), "tip must be lifted after its anchor");
    assert_eq!(quad_widths(&rt), vec![40, 80, 50, 60]);
    assert_eq!(
        rt.element_at(10.0, 30.0).and_then(|p| p.key().map(str::to_owned)),
        Some("second".into()),
    );
    rt.pointer_move(10.0, 30.0);
    rt.pointer_down(10.0, 30.0);
    rt.pointer_up(10.0, 30.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, vec!["second"]);
}

#[test]
fn raised_child_with_lower_slot_paints_after_raised_parent_without_overlays() {
    struct S {
        show_filler: bool,
        show_child: bool,
        pressed: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(120.0, 120.0);
        if s.show_filler {
            root = root.child(
                el().key("filler").absolute(0.0, 0.0).size(20.0, 20.0).transition(Transition::none()),
            );
        }
        let mut parent = el()
            .key("parent")
            .absolute(0.0, 0.0)
            .size(60.0, 60.0)
            .fill(Color::WHITE)
            .transition(Transition::none())
            .raise()
            .on_press(|s: &mut S| s.pressed.push("parent"));
        if s.show_child {
            parent = parent.child(
                el().key("child")
                    .absolute(0.0, 0.0)
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::none())
                    .raise()
                    .on_press(|s: &mut S| s.pressed.push("child")),
            );
        }
        root.child(parent).child(
            el().key("plain")
                .absolute(0.0, 0.0)
                .size(70.0, 70.0)
                .fill(Color::WHITE)
                .transition(Transition::none())
                .on_press(|s: &mut S| s.pressed.push("plain")),
        )
    }

    let mut rt = Runtime::new(
        S { show_filler: true, show_child: false, pressed: Vec::new() },
        view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Free `filler`'s lower slot, then mount `child` inside `parent` so `child` recycles it.
    rt.update(|s, tx| { s.show_filler = false; tx.instant(); });
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt.update(|s, tx| { s.show_child = true; tx.instant(); });
    rt.frame(0.0);

    assert!(!rt.core().tree.has_above && !rt.core().tree.has_portal);
    let parent_slot = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("parent")).expect("parent slot");
    let child_slot = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("child")).expect("child slot");
    assert!(child_slot < parent_slot, "expected child to recycle lower slot ({child_slot} vs {parent_slot})");
    assert_eq!(quad_widths(&rt), vec![70, 60, 40]);
    assert_eq!(rt.element_at(10.0, 10.0).and_then(|p| p.key().map(str::to_owned)), Some("child".into()));
    rt.pointer_move(10.0, 10.0);
    rt.pointer_down(10.0, 10.0);
    rt.pointer_up(10.0, 10.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, vec!["child"]);
}