use super::*;
use crate::{col, el, text};

struct State { dark: bool }

fn view(s: &State, _: &mut Cx<State>) -> El {
    let (bg, fg) = if s.dark { (Color::BLACK, Color::WHITE) } else { (Color::WHITE, Color::BLACK) };
    col().w_full().h_full().fill(bg).children((0..12).map(|i| {
        el().key(format!("row-{i}")).w_full().h(20.0).fill(bg).radius(4.0).opacity(0.9)
            .border(1.0, fg).shadow(2.0, 6.0, fg).outline(1.0, 1.0, fg)
            .hover(fg.alpha(0.1)).press(fg.alpha(0.2)).press_scale(0.97)
            .child(text(format!("row {i}")).color(fg))
            .child(el().w(8.0).h(8.0).gradient(bg, fg))
    }))
}

fn settled(dark: bool) -> Runtime<State> {
    let mut rt = Runtime::new(State { dark }, view, (200.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut n = 0;
    while n < 240 && rt.frame(1.0 / 120.0) { n += 1; }
    rt.scene.frame();
    rt
}

fn row(rt: &Runtime<State>) -> &Node {
    rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("row-3")).unwrap()
}

fn label(rt: &Runtime<State>) -> &Node {
    let row = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("row-3")).unwrap();
    rt.tree.nodes.iter().find(|n| n.parent() == Some(row) && n.text().is_some()).unwrap()
}

#[test]
fn a_static_tree_keeps_no_motion_tracks() {
    let mut rt = settled(false);
    assert_eq!(rt.scene.store().track_len(), 0, "nothing here has moved");
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.scene.store().track_len(), 0, "an unchanged rebuild makes none either");
}

#[test]
fn an_unchanged_commit_leaves_the_scene_clean() {
    let mut rt = settled(false);
    let tx = rt.transaction();
    rt.commit(&tx);
    assert!(rt.scene.frame().changed.is_empty(), "no node presents again");
}

#[test]
fn a_first_colour_change_still_crossfades_from_the_drawn_colour() {
    let mut rt = settled(false);
    rt.update(|s, _| s.dark = true);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    let n = row(&rt);
    let fill = rt.color(n.id, P_FILL, n.vis.fill);
    assert!(fill.r < 1.0 && fill.r > 0.0, "the fill is between white and black: {fill:?}");
    let l = label(&rt);
    let text = rt.color(l.id, P_TEXT, l.text().unwrap().color);
    assert!(text.r > 0.0 && text.r < 1.0, "the text is between black and white: {text:?}");
    let border = rt.color(n.id, P_BORDER, n.vis.border());
    assert!(border.r > 0.0 && border.r < 1.0, "the border is between black and white: {border:?}");
    let shadow = rt.color(n.id, P_SHADOWS[0], n.vis.shadows[0].color);
    assert!(shadow.r > 0.0 && shadow.r < 1.0, "the shadow is between black and white: {shadow:?}");
    let mut k = 0;
    while k < 240 && rt.frame(1.0 / 120.0) { k += 1; }
    let n = row(&rt);
    assert_eq!(rt.color(n.id, P_FILL, n.vis.fill), Color::BLACK);
    assert_eq!(rt.color(n.id, P_BORDER, n.vis.border()), Color::WHITE);
}

#[test]
fn an_instant_colour_change_lands_without_a_track() {
    let mut rt = settled(false);
    rt.update(|s, tx| { s.dark = true; tx.instant(); });
    rt.frame(1.0 / 120.0);
    let n = row(&rt);
    assert_eq!(rt.color(n.id, P_FILL, n.vis.fill), Color::BLACK);
    assert_eq!(rt.scene.store().track_len(), 0);
}

#[test]
fn rebuilding_reuses_node_paths_and_restores_on_layout_retry() {
    #[derive(Default)]
    struct RetryState { open: bool, tick: u32 }
    fn retry_view(s: &RetryState, cx: &mut Cx<RetryState>) -> El {
        let measured = cx.layout_size("box").map_or(10.0, |[w, _]| w * 0.5);
        let mut sheet = crate::row().key("sheet").w(60.0).h(40.0);
        if s.open {
            sheet = sheet
                .child(el().key("btn").w(30.0).h(20.0).focusable(true))
                .child(el().size(0.0, 0.0).focus_return("anchor"));
        }
        col().w_full().h_full()
            .child(el().key("box").w(if s.tick == 0 { 80.0 } else { 120.0 }).h(measured).child(text(format!("{}", s.tick))))
            .child(el().key("anchor").w(40.0).h(20.0).focusable(true))
            .child(sheet)
    }
    let mut rt = Runtime::new(RetryState { open: true, tick: 0 }, retry_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let ptr0 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("anchor")).unwrap().path.as_ptr();
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    let ptr1 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("anchor")).unwrap().path.as_ptr();
    assert_eq!(ptr0, ptr1, "steady-state rebuild moves the previous commit's path String in place");

    // Trigger both a layout-read settle retry (`tick = 1` changes `box` width) and `return_focus_to`
    // under `sheet` (whose own path was moved on the previous commit).
    let btn_path = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("btn")).unwrap().path.clone();
    rt.kbd.focus.focus = crate::runtime::focus_machine::Focus::On { path: btn_path.to_string(), hovered: false, from: None };
    rt.update(|s, _| { s.open = false; s.tick = 1; });
    rt.frame(1.0 / 120.0);
    let anchor_path = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("anchor")).unwrap().path.clone();
    assert_eq!(rt.kbd.focus.path(), Some(anchor_path.as_str()));
}

#[test]
fn changing_one_sibling_skips_resting_siblings_without_drift() {
    struct SibState { active: usize }
    fn sib_view(s: &SibState, _: &mut Cx<SibState>) -> El {
        col().w_full().h_full().children((0..8).map(|i| {
            let fg = if i == s.active { Color::WHITE } else { Color::BLACK };
            el().key(format!("r-{i}")).w_full().h(20.0).fill(fg).hover(fg.alpha(0.2)).focusable(true)
                .child(text(format!("item {i}")).color(fg))
        }))
    }
    let mut rt = Runtime::new(SibState { active: 0 }, sib_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}
    rt.pointer_move(20.0, 70.0); // hover row 3
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}

    rt.update(|s, _| s.active = 5);
    rt.frame(1.0 / 120.0);
    let r5 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("r-5")).unwrap().id;
    let r2 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("r-2")).unwrap().id;
    assert!(rt.scene.store().is_node_animating(r5), "changed sibling animates its colour");
    assert!(!rt.scene.store().is_node_animating(r2), "unchanged sibling stays at rest with no track");
    while rt.frame(1.0 / 120.0) {}

    let mut fresh = Runtime::new(SibState { active: 5 }, sib_view, (200.0, 200.0), Env::new(true, 1.0));
    fresh.frame(0.0);
    while fresh.frame(1.0 / 120.0) {}
    for k in 0..8 {
        let key = format!("r-{k}");
        let na = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key.as_str())).unwrap();
        let nb = fresh.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key.as_str())).unwrap();
        assert_eq!(rt.color(na.id, P_FILL, na.vis.fill), fresh.color(nb.id, P_FILL, nb.vis.fill));
    }
}

#[test]
fn finder_reuses_map_across_rewinds_and_resets_across_commits() {
    struct ListState { ids: Vec<u32> }
    fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
        col().w_full().h_full().children(s.ids.iter().map(|&k| {
            el().key(format!("k-{k}")).w_full().h(16.0).fill(Color::WHITE)
        }))
    }
    let mut rt = Runtime::new(ListState { ids: (0..200).collect() }, list_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut finder = Finder::default();

    // Commit 1: an out-of-step lookup builds the map once; rewinding reuses it without rebuilding.
    let old1_first = rt.tree.nodes[1].id;
    let old1_last = rt.tree.nodes[200].id;
    assert_eq!(finder.find(&rt.tree.nodes, old1_last), Some(200));
    assert_eq!(finder.map_builds(), 1);
    finder.rewind();
    assert_eq!(finder.find(&rt.tree.nodes, old1_last), Some(200));
    assert_eq!(finder.find(&rt.tree.nodes, old1_first), Some(1));
    assert_eq!(finder.find(&rt.tree.nodes, NodeId(u64::MAX)), None);
    assert_eq!(finder.map_builds(), 1, "rewind reuses the same map within one commit");
    let cap_large = finder.map_capacity();
    assert!(cap_large >= rt.tree.nodes.len());

    // Commit 2 (similar size, reversed order): `reset()` clears stale entries and reuses allocation.
    let removed_id = old1_first;
    rt.update(|s, tx| {
        s.ids = (1..200).rev().collect();
        tx.instant();
    });
    rt.frame(1.0 / 120.0);
    finder.reset();
    assert_eq!(finder.find(&rt.tree.nodes, removed_id), None, "stale id from commit 1 is gone");
    assert_eq!(finder.map_builds(), 2);
    assert_eq!(finder.map_capacity(), cap_large, "bucket capacity reused across same-sized commits");
    for (idx, n) in rt.tree.nodes.iter().enumerate() {
        assert_eq!(finder.find(&rt.tree.nodes, n.id), Some(idx));
    }

    // Commit 3 (much smaller tree): rebuilding shrinks sparse >4x capacity automatically.
    rt.update(|s, tx| {
        s.ids = vec![10, 20];
        tx.instant();
    });
    rt.frame(1.0 / 120.0);
    finder.reset();
    let tail = rt.tree.nodes.last().unwrap().id;
    assert_eq!(finder.find(&rt.tree.nodes, tail), Some(rt.tree.nodes.len() - 1));
    assert!(finder.map_capacity() < cap_large, "sparse capacity shrank from {cap_large} to {}", finder.map_capacity());
}

#[test]
fn fold_limit_uses_old_nodes_index_when_node_index_shifted() {
    struct FoldState { prefix: usize }
    fn fold_view(s: &FoldState, _: &mut Cx<FoldState>) -> El {
        let mut list = col().key("stack").w(200.0).h_full().growth(crate::GrowthSpec::default());
        for i in 0..s.prefix {
            list = list.child(el().key(format!("pre-{i}")).w_full().h(40.0).fill(Color::WHITE));
        }
        list = list.child(el().key("target").w_full().h(60.0).fill(Color::WHITE).fold_glide(Spring::new(0.18, 0.0)));
        col().w_full().h_full().child(list)
    }
    let mut rt = Runtime::new(FoldState { prefix: 1 }, fold_view, (200.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let old_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("target")).unwrap();
    let target_id = rt.tree.nodes[old_idx].id;
    let mut finder = Finder::default();
    let expected = rt.core().fold_limit(target_id, old_idx, &mut finder);
    assert!(expected.is_finite(), "drawn target has finite fold_limit: {expected}");

    // Simulate the mid-apply state where `node_index` points to a shifted index (> old_nodes.len())
    // while `tree.nodes` and `paint.drawn` still hold the previous commit.
    let shifted_hint = rt.tree.nodes.len() + 5;
    rt.tree.node_index.insert(target_id, shifted_hint);
    let mut finder2 = Finder::default();
    let actual = rt.core().fold_limit(target_id, shifted_hint, &mut finder2);
    assert_eq!(actual, expected, "fold_limit must look up old_nodes, not shifted new node_index");
}
