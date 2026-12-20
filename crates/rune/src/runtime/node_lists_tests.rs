use super::*;
use crate::{Env, Runtime, ScrollSpec, Transition, col, el, text};

#[derive(Default)]
struct S {
    show: bool,
    rows: usize,
    extra: usize,
}

fn view(s: &S, _: &mut crate::Cx<S>) -> crate::El {
    let mut root = col().w_full().h_full()
        .child(crate::memo("kept", 0u32, || el().key("kept").h(10.0).on_layout(|_: &mut S, _| {})));
    for i in 0..s.extra {
        root = root.child(el().key(format!("x{i}")).h(5.0));
    }
    if s.show {
        root = root.child(el().key("card").h(20.0).transition(Transition::opacity())
            .on_layout(|_: &mut S, _| {})
            .on_visible(|_: &mut S, _, _| {})
            .on_drawn_layout(|_: &mut S, _| {}));
    }
    root.child(col().key("scroll").w_full().h(100.0).scroll(ScrollSpec { stick_bottom: false })
        .on_scroll_offset(|_| {})
        .child(col().key("rows").w_full().growth(crate::GrowthSpec::default())
            .virtual_rows(s.rows, 20.0, |_: &S, i| format!("r{i}").into(), |_: &S, i| text(format!("row {i}")).h(20.0))
            .on_visible_rows(|_: &mut S, _| false)))
}

fn frames(rt: &mut Runtime<S>, n: usize, dt: f64) {
    for _ in 0..n { rt.frame(dt); }
}

fn keyed<T: 'static>(rt: &Runtime<T>, key: &str) -> Vec<usize> {
    rt.tree.nodes.iter().enumerate().filter(|(_, n)| n.key.as_deref() == Some(key)).map(|(i, _)| i).collect()
}

/// The kept lists, checked against lists made from the nodes now and against where the keyed
/// elements sit.
fn in_step(rt: &mut Runtime<S>, card: bool) -> Rc<NodeLists> {
    let lists = rt.core_mut().node_lists();
    assert_eq!(*lists, NodeLists::of(&rt.tree.nodes));
    let card_at = keyed(rt, "card");
    assert_eq!(card_at.len(), usize::from(card), "{:?}", card_at);
    let mut layout = keyed(rt, "kept");
    layout.extend(&card_at);
    layout.sort_unstable();
    assert_eq!(lists.on_layout, layout);
    assert_eq!(lists.on_visible, card_at);
    assert_eq!(lists.on_drawn_layout, card_at);
    assert_eq!(lists.scrolls, keyed(rt, "scroll"));
    assert_eq!(lists.on_scroll_offset, keyed(rt, "scroll"));
    assert_eq!(lists.on_visible_rows, keyed(rt, "rows"));
    assert!(lists.at_bottom.is_empty() && lists.live.is_empty());
    lists
}

#[test]
fn the_lists_follow_the_nodes_through_commits_memo_reuse_remounts_and_exits() {
    let mut rt = Runtime::new(S { show: true, rows: 100, extra: 0 }, view, (300.0, 400.0), Env::default());
    frames(&mut rt, 4, 1.0 / 60.0);
    while rt.frame(1.0 / 60.0) {}
    let first = in_step(&mut rt, true);
    rt.frame(1.0 / 60.0);
    assert!(Rc::ptr_eq(&first, &rt.core_mut().node_lists()), "a frame without a commit keeps the lists");
    drop(first);

    // A commit that moves every later node, around a memo that's reused.
    rt.update(|s, _| s.extra = 3);
    frames(&mut rt, 4, 1.0 / 60.0);
    in_step(&mut rt, true);

    // Scrolling the list mounts other rows.
    let before = rt.commit.virtuals.values().next().map(|v| v.range.clone());
    for _ in 0..6 {
        rt.wheel(150.0, 100.0, -120.0);
        frames(&mut rt, 2, 1.0 / 60.0);
        in_step(&mut rt, true);
    }
    assert_ne!(rt.commit.virtuals.values().next().map(|v| v.range.clone()), before, "rows remounted");

    // The card fades out: it stays among the nodes, and in the lists, until its exit ends.
    rt.update(|s, _| s.show = false);
    frames(&mut rt, 2, 1.0 / 60.0);
    let card = keyed(&rt, "card");
    assert_eq!(card.len(), 1, "exiting, still a node");
    in_step(&mut rt, true);
    let path = rt.tree.nodes[card[0]].path.clone();
    assert_eq!(rt.core().live_index(&path), None, "on its way out");
    assert_eq!(rt.tree.find_path(&path, |_| true), Some(card[0]));

    // Pruned once its exit ends.
    frames(&mut rt, 10, 0.25);
    in_step(&mut rt, false);
    assert_eq!(rt.tree.find_path(&path, |_| true), None);

    // Back, and the rows fewer.
    rt.update(|s, _| { s.show = true; s.rows = 3; });
    frames(&mut rt, 4, 1.0 / 60.0);
    in_step(&mut rt, true);
}

#[test]
fn a_tree_with_no_observers_lists_none_and_reports_nothing() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut crate::Cx<()>| col().w_full().h_full().child(el().key("a").h(10.0)),
        (300.0, 200.0),
        Env::default(),
    );
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    let lists = rt.core_mut().node_lists();
    assert_eq!(*lists, NodeLists::of(&rt.tree.nodes));
    assert_eq!(lists.rewind_targets(&rt.tree.nodes), keyed(&rt, "a").as_slice());
    assert!(lists.scrolls.is_empty() && lists.on_layout.is_empty() && lists.on_screen_layout.is_empty());
    assert!(lists.on_drawn_layout.is_empty() && lists.on_visible.is_empty() && lists.live.is_empty());
    assert!(!rt.core_mut().report_drawn());
    assert!(!rt.core_mut().report_visible());
    assert!(rt.frame.queue.is_empty());

    // An unkeyed, unnamed tree leaves every list (including rewind_targets) empty.
    let mut plain = Runtime::new(
        (),
        |_: &(), _: &mut crate::Cx<()>| col().w_full().h_full().child(el().h(10.0)),
        (300.0, 200.0),
        Env::default(),
    );
    plain.frame(0.0);
    assert_eq!(*plain.core_mut().node_lists(), NodeLists::default());
}

#[test]
fn a_path_finds_its_node_through_its_id_or_a_scan_when_the_index_is_stale() {
    let mut rt = Runtime::new(S { show: true, rows: 10, extra: 2 }, view, (300.0, 400.0), Env::default());
    frames(&mut rt, 3, 1.0 / 60.0);
    for i in 0..rt.tree.nodes.len() {
        let path = rt.tree.nodes[i].path.clone();
        assert_eq!(rt.tree.find_path(&path, |_| true), Some(i), "{path}");
        assert_eq!(rt.tree.find_path(&path, |_| false), None, "{path}");
    }
    assert_eq!(rt.tree.find_path("no/such/path", |_| true), None);

    // An index that names another node (as mid-commit, when it describes the next tree).
    let (a, b) = (keyed(&rt, "x0")[0], keyed(&rt, "x1")[0]);
    let (path_a, id_a) = (rt.tree.nodes[a].path.clone(), rt.tree.nodes[a].id);
    rt.tree.node_index.insert(id_a, b);
    assert_eq!(rt.tree.find_path(&path_a, |_| true), Some(a));
}

#[test]
fn live_sources_tracks_pixels_live_text_and_bindings_across_memo_reuse_and_wakes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct LiveApp {
        tick: u32,
        px: crate::Pixels,
        label: crate::LiveText,
        op: crate::Live<f32>,
    }

    fn live_view(s: &LiveApp, _: &mut crate::Cx<LiveApp>) -> crate::El {
        let mut root = col().w_full().h_full().child(crate::memo("media-memo", 0u32, || {
            col()
                .key("media-memo")
                .child(el().key("memo-px").size(16.0, 16.0).pixels(&s.px))
                .child(text("init").key("memo-live-txt").live_text(&s.label))
        }));
        for i in 0..40 {
            root = root.child(el().key(format!("static-{i}")).h(4.0));
        }
        root.child(el().key("dyn-op").size(10.0, 10.0).live_opacity(&s.op))
            .child(text(format!("tick {}", s.tick)).key("tick"))
    }

    let px = crate::Pixels::new();
    px.set(2, 2, vec![255u8; 16]);
    let label = crate::LiveText::new("v0");
    let op = crate::Live::new(1.0f32);
    let mut rt = Runtime::new(
        LiveApp { tick: 0, px: px.clone(), label: label.clone(), op: op.clone() },
        live_view,
        (300.0, 400.0),
        Env::default(),
    );
    let wakes = Arc::new(AtomicUsize::new(0));
    rt.set_live_waker({
        let wakes = wakes.clone();
        Arc::new(move || { wakes.fetch_add(1, Ordering::SeqCst); })
    });
    rt.frame(0.0);

    let check = |rt: &mut Runtime<LiveApp>| {
        let lists = rt.core_mut().node_lists();
        assert_eq!(*lists, NodeLists::of(&rt.tree.nodes));
        let px_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("memo-px")).unwrap();
        let txt_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("memo-live-txt")).unwrap();
        let op_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("dyn-op")).unwrap();
        assert_eq!(lists.live_sources, vec![px_idx, txt_idx, op_idx]);
        assert_eq!(lists.live, vec![txt_idx, op_idx], "pixels-only node stays out of latch_live list");
    };

    check(&mut rt);

    // Mutate a sibling so `media-memo` is carried via `memo_reused` (`NodeLists::carry_range`).
    let builds0 = rt.commit.memo_builds();
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_builds(), builds0, "media-memo must be reused");
    check(&mut rt);

    // Publishing to the reused memo's Pixels must still wake the runtime through `live_sources`.
    let _ = rt.core_mut().take_live_wake();
    let before = wakes.load(Ordering::SeqCst);
    px.set(2, 2, vec![128u8; 16]);
    assert!(
        wakes.load(Ordering::SeqCst) > before,
        "reused memo Pixels must stay subscribed via NodeLists::live_sources"
    );
}

#[test]
fn rewind_targets_is_lazy_matches_predicate_invalidates_and_ignores_cache_in_eq() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut crate::Cx<()>| {
            col()
                .w_full()
                .h_full()
                .child(el().key("k0").h(10.0))
                .child(el().h(10.0))
                .child(el().trace_name("traced").h(10.0))
                .child(el().key("both").trace_name("both_trace").h(10.0))
        },
        (300.0, 200.0),
        Env::default(),
    );
    rt.frame(0.0);

    let lists = rt.core_mut().node_lists();
    let unqueried = NodeLists::of(&rt.tree.nodes);
    assert_eq!(lists.estimated_bytes(), 0, "rewind_targets must stay unallocated until queried");
    assert_eq!(unqueried.estimated_bytes(), 0);
    assert_eq!(*lists, unqueried);

    let expected: Vec<usize> = rt
        .tree
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| (n.key.is_some() || n.trace_name.is_some()).then_some(i))
        .collect();
    assert_eq!(expected.len(), 3);

    let got = lists.rewind_targets(&rt.tree.nodes);
    assert_eq!(got, expected.as_slice());
    assert!(got.windows(2).all(|w| w[0] < w[1]), "rewind_targets must stay strictly ascending");
    assert!(std::ptr::eq(got.as_ptr(), lists.rewind_targets(&rt.tree.nodes).as_ptr()));
    assert!(lists.estimated_bytes() >= expected.len() * size_of::<usize>());

    // `PartialEq` compares only the 16 eager lists, without populating the lazy cache.
    assert_eq!(*lists, unqueried);
    assert_eq!(unqueried, *lists);
    assert_eq!(unqueried.estimated_bytes(), 0);

    // Every mutating method resets the cached buffer back to 0 B.
    let mut scratch = NodeLists::of(&rt.tree.nodes);
    for reset in [
        NodeLists::clear as fn(&mut NodeLists),
        NodeLists::rest,
        NodeLists::rest_clear,
    ] {
        assert_eq!(scratch.rewind_targets(&rt.tree.nodes), expected.as_slice());
        assert!(scratch.estimated_bytes() > 0);
        reset(&mut scratch);
        assert_eq!(scratch.estimated_bytes(), 0);
    }

    // `copy_from` drops the destination cache and does not copy the source's populated cache.
    assert_eq!(scratch.rewind_targets(&rt.tree.nodes), expected.as_slice());
    scratch.copy_from(&lists);
    assert_eq!(scratch.estimated_bytes(), 0);

    // `push_node` and `carry_range` also clear a populated cache.
    assert_eq!(scratch.rewind_targets(&rt.tree.nodes), expected.as_slice());
    scratch.push_node(0, &rt.tree.nodes[0]);
    assert_eq!(scratch.estimated_bytes(), 0);

    assert_eq!(scratch.rewind_targets(&rt.tree.nodes), expected.as_slice());
    scratch.carry_range(&unqueried, 0, rt.tree.nodes.len(), 0);
    assert_eq!(scratch.estimated_bytes(), 0);

    // After invalidation, querying an unkeyed, unnamed tree returns empty with 0 B retained.
    let mut plain = Runtime::new(
        (),
        |_: &(), _: &mut crate::Cx<()>| col().w_full().h_full().child(el().h(10.0)),
        (300.0, 200.0),
        Env::default(),
    );
    plain.frame(0.0);
    scratch.copy_from(&NodeLists::of(&plain.tree.nodes));
    assert!(scratch.rewind_targets(&plain.tree.nodes).is_empty());
    assert_eq!(scratch.estimated_bytes(), 0);
}
