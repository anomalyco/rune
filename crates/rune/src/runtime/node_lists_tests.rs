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

fn keyed(rt: &Runtime<S>, key: &str) -> Vec<usize> {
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
    let mut rt = Runtime::new((), |_: &(), _: &mut crate::Cx<()>| col().w_full().h_full().child(el().key("a").h(10.0)), (300.0, 200.0), Env::default());
    for _ in 0..4 { rt.frame(1.0 / 60.0); }
    let lists = rt.core_mut().node_lists();
    assert_eq!(*lists, NodeLists::default());
    assert!(!rt.core_mut().report_drawn());
    assert!(!rt.core_mut().report_visible());
    assert!(rt.frame.queue.is_empty());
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
