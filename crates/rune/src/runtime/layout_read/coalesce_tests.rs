//! Regression tests for `ObserverBatch` linear-time coalescing and cached scrollport rect
//! resolution on `exact_tree && meta_ready` layout observer passes.

use super::{ObserverBatch, ObserverScope, cached_laid_out_tree};
use crate::el::Flow;
use crate::runtime::RuntimeCore;
use crate::runtime::input::action::{Action, ActionQueue};
use crate::runtime::types::NodePath;
use crate::{Cx, El, Env, IntersectionEntry, Runtime, ScrollSpec, col, el};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Act {
    Focus(bool),
    Hover(String),
    Layout(String, [u32; 4]),
    Screen(String, [u32; 4]),
    Drawn(String, [u32; 4], bool),
    Visible(String, bool),
    Intersection(String, u32),
}

impl Act {
    fn into_action(self) -> Action {
        match self {
            Self::Focus(on) => Action::WindowFocus(on),
            Self::Hover(p) => Action::Hover(NodePath::from(p)),
            Self::Layout(p, r) => Action::Layout(NodePath::from(p), r.map(f32::from_bits)),
            Self::Screen(p, r) => Action::ScreenLayout(NodePath::from(p), r.map(f32::from_bits)),
            Self::Drawn(p, r, ext) => {
                Action::DrawnLayout(NodePath::from(p), r.map(f32::from_bits), ext)
            }
            Self::Visible(p, on) => Action::Visible(NodePath::from(p), on),
            Self::Intersection(p, ratio_bits) => Action::Intersection(
                NodePath::from(p),
                IntersectionEntry::from_parts(
                    ratio_bits != 0,
                    f32::from_bits(ratio_bits),
                    [0.0; 4],
                    [0.0; 4],
                    [0.0; 4],
                ),
            ),
        }
    }

    fn from_action(action: &Action) -> Self {
        match action {
            Action::WindowFocus(on) => Self::Focus(*on),
            Action::Hover(p) => Self::Hover(p.as_str().to_owned()),
            Action::Layout(p, r) => Self::Layout(p.as_str().to_owned(), r.map(f32::to_bits)),
            Action::ScreenLayout(p, r) => Self::Screen(p.as_str().to_owned(), r.map(f32::to_bits)),
            Action::DrawnLayout(p, r, ext) => {
                Self::Drawn(p.as_str().to_owned(), r.map(f32::to_bits), *ext)
            }
            Action::Visible(p, on) => Self::Visible(p.as_str().to_owned(), *on),
            Action::Intersection(p, e) => {
                Self::Intersection(p.as_str().to_owned(), e.intersection_ratio.to_bits())
            }
            _ => panic!("unexpected Action variant in test queue"),
        }
    }
}

fn rect_bits(x: f32, y: f32, w: f32, h: f32) -> [u32; 4] {
    [x, y, w, h].map(f32::to_bits)
}

fn retain_push_oracle(prior: &[Act], pushed: &[Act], scope: ObserverScope) -> Vec<Act> {
    let mut queue = ActionQueue::default();
    for act in prior {
        queue.push(act.clone().into_action());
    }
    for act in pushed {
        let a = act.clone().into_action();
        match (scope, &a) {
            (ObserverScope::Layout, Action::Layout(path, _)) => {
                queue.retain(|q| !matches!(q, Action::Layout(p, _) if *p == *path));
            }
            (ObserverScope::ScreenLayout, Action::ScreenLayout(path, _)) => {
                queue.retain(|q| !matches!(q, Action::ScreenLayout(p, _) if *p == *path));
            }
            (ObserverScope::DrawnLayout, Action::DrawnLayout(path, ..)) => {
                queue.retain(|q| !matches!(q, Action::DrawnLayout(p, ..) if *p == *path));
            }
            (ObserverScope::Visible, Action::Visible(path, _)) => {
                queue.retain(|q| !matches!(q, Action::Visible(p, _) if *p == *path));
            }
            (ObserverScope::Visible, Action::Intersection(path, _)) => {
                queue.retain(|q| !matches!(q, Action::Intersection(p, _) if *p == *path));
            }
            _ => {}
        }
        queue.push(a);
    }
    queue.iter().map(Act::from_action).collect()
}

fn run_batch(prior: &[Act], pushed: &[Act], unique_paths: bool, scope: ObserverScope) -> Vec<Act> {
    let mut queue = ActionQueue::default();
    for act in prior {
        queue.push(act.clone().into_action());
    }
    let batch = ObserverBatch::begin(&queue, unique_paths, scope);
    for act in pushed {
        queue.push(act.clone().into_action());
    }
    batch.finish(&mut queue);
    queue.iter().map(Act::from_action).collect()
}

#[test]
fn observer_batch_matches_retain_push_with_interleaved_and_distinct_variants() {
    let prior = vec![
        Act::Layout("a".into(), rect_bits(1.0, 2.0, 10.0, 10.0)),
        Act::Focus(true),
        Act::Screen("a".into(), rect_bits(11.0, 12.0, 10.0, 10.0)),
        Act::Hover("btn".into()),
        Act::Layout("untouched".into(), rect_bits(3.0, 4.0, 5.0, 5.0)),
        Act::Layout("untouched".into(), rect_bits(6.0, 7.0, 5.0, 5.0)),
        Act::Screen("b".into(), rect_bits(20.0, 21.0, 10.0, 10.0)),
        Act::Drawn("a".into(), rect_bits(1.0, 1.0, 8.0, 8.0), false),
        Act::Visible("v".into(), true),
        Act::Intersection("v".into(), 0.25_f32.to_bits()),
        Act::Focus(false),
    ];

    let layout_pushed = vec![
        Act::Layout("b".into(), rect_bits(30.0, 31.0, 10.0, 10.0)),
        Act::Layout("a".into(), rect_bits(40.0, 41.0, 10.0, 10.0)),
        Act::Layout(String::new(), rect_bits(0.0, 0.0, 2.0, 2.0)),
    ];
    for unique in [false, true] {
        assert_eq!(
            run_batch(&prior, &layout_pushed, unique, ObserverScope::Layout),
            retain_push_oracle(&prior, &layout_pushed, ObserverScope::Layout),
            "Layout batch must preserve interleaved actions, ScreenLayout, and untouched duplicates (unique={unique})",
        );
    }

    let screen_single = vec![Act::Screen("a".into(), rect_bits(99.0, 98.0, 10.0, 10.0))];
    for unique in [false, true] {
        assert_eq!(
            run_batch(&prior, &screen_single, unique, ObserverScope::ScreenLayout),
            retain_push_oracle(&prior, &screen_single, ObserverScope::ScreenLayout),
            "single-emission ScreenLayout batch must coalesce prior match only (unique={unique})",
        );
    }

    let drawn_pushed = vec![
        Act::Drawn("a".into(), rect_bits(2.0, 2.0, 8.0, 8.0), true),
        Act::Drawn("c".into(), rect_bits(5.0, 5.0, 8.0, 8.0), false),
    ];
    assert_eq!(
        run_batch(&prior, &drawn_pushed, true, ObserverScope::DrawnLayout),
        retain_push_oracle(&prior, &drawn_pushed, ObserverScope::DrawnLayout),
    );

    let vis_pushed = vec![
        Act::Visible("v".into(), false),
        Act::Intersection("v".into(), 0.75_f32.to_bits()),
        Act::Visible("w".into(), true),
    ];
    assert_eq!(
        run_batch(&prior, &vis_pushed, true, ObserverScope::Visible),
        retain_push_oracle(&prior, &vis_pushed, ObserverScope::Visible),
        "Visible and Intersection on the same path must never collide",
    );

    // Visible-only emission must leave prior Intersection for the same path intact.
    let vis_only = vec![Act::Visible("v".into(), false)];
    assert_eq!(
        run_batch(&prior, &vis_only, true, ObserverScope::Visible),
        retain_push_oracle(&prior, &vis_only, ObserverScope::Visible),
    );

    // Empty emission must leave pre-existing queue entries (including untouched duplicates) intact.
    assert_eq!(run_batch(&prior, &[], false, ObserverScope::Layout), prior);
    assert_eq!(run_batch(&prior, &[], true, ObserverScope::Layout), prior);
}

#[test]
fn observer_batch_single_event_fast_path_and_duplicate_paths_match_oracle() {
    let unrelated_prior = vec![
        Act::Focus(true),
        Act::Screen("a".into(), rect_bits(1.0, 2.0, 3.0, 4.0)),
        Act::Hover("h".into()),
    ];
    let unique_pushed = vec![
        Act::Layout("a".into(), rect_bits(10.0, 0.0, 4.0, 4.0)),
        Act::Layout("b".into(), rect_bits(20.0, 0.0, 4.0, 4.0)),
        Act::Layout("c".into(), rect_bits(30.0, 0.0, 4.0, 4.0)),
    ];
    assert_eq!(
        run_batch(&unrelated_prior, &unique_pushed, true, ObserverScope::Layout),
        retain_push_oracle(&unrelated_prior, &unique_pushed, ObserverScope::Layout),
    );
    assert_eq!(
        run_batch(&[], &unique_pushed, true, ObserverScope::Layout),
        unique_pushed,
    );

    // Duplicate paths within a single unsynced pass must collapse to the latest emission in order.
    let dup_pushed = vec![
        Act::Layout("dup".into(), rect_bits(1.0, 0.0, 4.0, 4.0)),
        Act::Layout("mid".into(), rect_bits(2.0, 0.0, 4.0, 4.0)),
        Act::Layout("dup".into(), rect_bits(3.0, 0.0, 4.0, 4.0)),
        Act::Layout("mid".into(), rect_bits(4.0, 0.0, 4.0, 4.0)),
        Act::Layout("tail".into(), rect_bits(5.0, 0.0, 4.0, 4.0)),
    ];
    assert_eq!(
        run_batch(&unrelated_prior, &dup_pushed, false, ObserverScope::Layout),
        retain_push_oracle(&unrelated_prior, &dup_pushed, ObserverScope::Layout),
    );
    let prior_with_dup = vec![
        Act::Layout("dup".into(), rect_bits(0.0, 0.0, 4.0, 4.0)),
        Act::Focus(false),
        Act::Layout("keep".into(), rect_bits(9.0, 0.0, 4.0, 4.0)),
    ];
    assert_eq!(
        run_batch(&prior_with_dup, &dup_pushed, false, ObserverScope::Layout),
        retain_push_oracle(&prior_with_dup, &dup_pushed, ObserverScope::Layout),
    );

    // Visible + Intersection duplicates on the same path inside one unsynced pass stay distinct.
    let dup_vis = vec![
        Act::Visible("x".into(), true),
        Act::Intersection("x".into(), 0.25_f32.to_bits()),
        Act::Visible("x".into(), false),
        Act::Intersection("x".into(), 0.5_f32.to_bits()),
    ];
    assert_eq!(
        run_batch(&[], &dup_vis, false, ObserverScope::Visible),
        retain_push_oracle(&[], &dup_vis, ObserverScope::Visible),
    );
}

#[test]
fn screen_layout_window_origin_drag_coalesces_across_interleaved_actions() {
    #[derive(Default)]
    struct S;
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(300.0, 200.0)
            .child(
                el().key("a")
                    .size(40.0, 20.0)
                    .on_layout(|_: &mut S, _| {})
                    .on_screen_layout(|_: &mut S, _| {}),
            )
            .child(el().key("b").size(40.0, 20.0).on_screen_layout(|_: &mut S, _| {}))
    }

    let mut rt = Runtime::new(S, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let core = rt.core_mut();
    assert!(core.frame.queue.is_empty());

    let a_path = core.tree.iter_nodes().find(|n| n.named("a")).unwrap().path.clone();
    core.frame.queue.push(Action::Layout(a_path.clone(), [7.0, 8.0, 9.0, 10.0]));
    assert!(core.set_window_origin((10.0, 20.0)));
    core.frame.queue.push(Action::WindowFocus(true));
    assert!(core.set_window_origin((50.0, 80.0)));

    let snap: Vec<Act> = core.frame.queue.iter().map(Act::from_action).collect();
    let b_path = core.tree.iter_nodes().find(|n| n.named("b")).unwrap().path.clone();
    assert_eq!(
        snap,
        vec![
            Act::Layout(a_path.as_str().to_owned(), rect_bits(7.0, 8.0, 9.0, 10.0)),
            Act::Focus(true),
            Act::Screen(a_path.as_str().to_owned(), rect_bits(50.0, 80.0, 40.0, 20.0)),
            Act::Screen(b_path.as_str().to_owned(), rect_bits(50.0, 100.0, 40.0, 20.0)),
        ],
    );
}

#[test]
fn cached_scrollport_rects_match_laid_out_tree_bit_for_bit_across_nested_scrolls() {
    #[derive(Default)]
    struct S;
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(400.0, 400.0).child(
            col().key("outer").size(300.0, 300.0).scroll_xy().child(
                col().key("mid").size(250.0, 250.0).scroll_xy().child(
                    col().key("inner").size(200.0, 200.0).scroll_xy().child(
                        el().key("leaf")
                            .size(50.0, 30.0)
                            .on_layout_any_exact(|_, tx| tx.live_only()),
                    ),
                ),
            ),
        )
    }

    let mut rt = Runtime::new(S, view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    let find = |rt: &Runtime<S>, key: &str| {
        rt.core()
            .tree
            .walk_nodes()
            .find_map(|(i, n)| n.named(key).then_some((i, n.id)))
            .unwrap()
    };
    let (_, outer_id) = find(&rt, "outer");
    let (_, mid_id) = find(&rt, "mid");
    let (_, inner_id) = find(&rt, "inner");
    let (leaf_idx, _) = find(&rt, "leaf");

    // Non-associative f64 triples (inner +1e16, mid -1e16, outer +3.25 / +2.5) with RTL X on mid:
    // child-to-root order yields (-2.5, -3.25), whereas root-to-child rounds against 1e16 (ulp = 2).
    let core = rt.core_mut();
    assert!(!core.tree.has_sticky && core.commit.virtuals.is_empty());
    let set = |core: &mut RuntimeCore, id, y: f64, x: f64, flow: Flow| {
        let st = core.scroll.scrolls.entry(id).or_default();
        st.offset = y;
        st.x.offset = x;
        st.x.flow = flow;
    };
    set(core, inner_id, 1.0e16, 1.0e16, Flow::Ltr);
    set(core, mid_id, -1.0e16, 1.0e16, Flow::Rtl);
    set(core, outer_id, 3.25, 2.5, Flow::Ltr);

    let expected = core.laid_out_tree(leaf_idx);
    let scrollports = [
        (inner_id, (1.0e16_f64.to_bits(), 1.0e16_f64.to_bits())),
        (mid_id, ((-1.0e16_f64).to_bits(), (-1.0e16_f64).to_bits())),
        (outer_id, (3.25_f64.to_bits(), 2.5_f64.to_bits())),
    ];
    let direct = cached_laid_out_tree(
        core.geom(),
        core.tree.node(leaf_idx),
        leaf_idx,
        &[0, 1, 2],
        &scrollports,
    );
    assert_eq!(direct.map(f32::to_bits), expected.map(f32::to_bits));

    core.frame.queue.retain(|_| false);
    assert!(core.report_layout());
    let queued_rects = |core: &RuntimeCore| -> Vec<[u32; 4]> {
        core.frame
            .queue
            .iter()
            .filter_map(|a| match a {
                Action::Layout(_, r) => Some(r.map(f32::to_bits)),
                _ => None,
            })
            .collect()
    };
    assert_eq!(queued_rects(core), vec![expected.map(f32::to_bits)]);

    // A sub-half-point update on `on_layout_any_exact` still fires and coalesces the earlier entry.
    set(core, outer_id, 3.375, 2.5, Flow::Ltr);
    let expected2 = core.laid_out_tree(leaf_idx);
    assert!(core.report_layout());
    assert_eq!(queued_rects(core), vec![expected2.map(f32::to_bits)]);
}

#[test]
fn cached_scrollport_path_falls_back_for_sticky_above_and_non_scroll_entries() {
    #[derive(Default)]
    struct S;
    fn queued_layout(core: &RuntimeCore, path: &NodePath) -> Option<[f32; 4]> {
        core.frame.queue.iter().find_map(|a| match a {
            Action::Layout(p, r) if *p == *path => Some(*r),
            _ => None,
        })
    }

    // 1. Sticky ancestor disables cached scrollport subtraction (`tree.has_sticky == true`).
    fn sticky_view(_: &S, _: &mut Cx<S>) -> El {
        col().size(300.0, 200.0).child(
            col()
                .key("scroll")
                .size(200.0, 100.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .w_full()
                        .child(el().w_full().h(20.0))
                        .child(
                            el().key("hdr")
                                .w_full()
                                .h(24.0)
                                .sticky_top(8.0)
                                .on_layout(|_: &mut S, _| {}),
                        )
                        .child(el().w_full().h(300.0)),
                ),
        )
    }
    let mut rt_sticky = Runtime::new(S, sticky_view, (300.0, 200.0), Env::new(true, 1.0));
    rt_sticky.frame(0.0);
    rt_sticky.frame(1.0 / 60.0);
    rt_sticky.frame(1.0 / 60.0);
    let core = rt_sticky.core_mut();
    assert!(core.tree.has_sticky);
    let scroll_id = core.tree.iter_nodes().find(|n| n.named("scroll")).unwrap().id;
    let hdr_idx = core.tree.walk_nodes().find_map(|(i, n)| n.named("hdr").then_some(i)).unwrap();
    let hdr_path = core.tree.node(hdr_idx).path.clone();
    core.scroll.scrolls.entry(scroll_id).or_default().offset = 30.0;
    core.frame.queue.retain(|_| false);
    assert!(core.report_layout());
    assert_eq!(
        queued_layout(core, &hdr_path).expect("sticky header must report").map(f32::to_bits),
        core.laid_out_tree(hdr_idx).map(f32::to_bits),
    );

    // 2. Anchored overlay (`has_above == true`) falls back even while `tree.has_sticky == false`.
    fn above_view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(300.0, 200.0)
            .child(
                col()
                    .key("scroll")
                    .size(200.0, 120.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .w_full()
                            .child(el().w_full().h(60.0))
                            .child(
                                el().key("anchor")
                                    .size(60.0, 20.0)
                                    .on_layout(|_: &mut S, _| {}),
                            )
                            .child(el().w_full().h(300.0)),
                    ),
            )
            .child(
                el().key("tip")
                    .size(40.0, 20.0)
                    .above("anchor", 4.0)
                    .on_layout(|_: &mut S, _| {}),
            )
    }
    let mut rt_above = Runtime::new(S, above_view, (300.0, 200.0), Env::new(true, 1.0));
    rt_above.frame(0.0);
    rt_above.frame(1.0 / 60.0);
    rt_above.frame(1.0 / 60.0);
    let core = rt_above.core_mut();
    assert!(!core.tree.has_sticky);
    let scroll_id = core.tree.iter_nodes().find(|n| n.named("scroll")).unwrap().id;
    let anchor_idx =
        core.tree.walk_nodes().find_map(|(i, n)| n.named("anchor").then_some(i)).unwrap();
    let tip_idx = core.tree.walk_nodes().find_map(|(i, n)| n.named("tip").then_some(i)).unwrap();
    let anchor_path = core.tree.node(anchor_idx).path.clone();
    let tip_path = core.tree.node(tip_idx).path.clone();
    core.scroll.scrolls.entry(scroll_id).or_default().offset = 20.0;
    core.frame.queue.retain(|_| false);
    assert!(core.report_layout());
    assert_eq!(
        queued_layout(core, &anchor_path).expect("anchor must report").map(f32::to_bits),
        core.laid_out_tree(anchor_idx).map(f32::to_bits),
    );
    assert_eq!(
        queued_layout(core, &tip_path).expect("anchored tip must report").map(f32::to_bits),
        core.laid_out_tree(tip_idx).map(f32::to_bits),
    );

    // 3. A stale `scroll.scrolls` entry on a non-scroll ancestor must never be subtracted.
    fn plain_view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 200.0).child(
            col().key("plain").size(100.0, 100.0).child(
                el().key("leaf")
                    .size(40.0, 20.0)
                    .on_layout_any_exact(|_, tx| tx.live_only()),
            ),
        )
    }
    let mut rt_plain = Runtime::new(S, plain_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_plain.frame(0.0);
    rt_plain.frame(1.0 / 60.0);
    rt_plain.frame(1.0 / 60.0);
    let core = rt_plain.core_mut();
    let plain_id = core.tree.iter_nodes().find(|n| n.named("plain")).unwrap().id;
    let leaf_idx = core.tree.walk_nodes().find_map(|(i, n)| n.named("leaf").then_some(i)).unwrap();
    core.scroll.scrolls.entry(plain_id).or_default().offset = 10.0;
    // Flip scale to force a full `report_rects` gate rebuild without running `prune_detached_tables`.
    core.env.scale = 2.0;
    assert!(core.report_layout());
    core.frame.queue.retain(|_| false);
    core.scroll.scrolls.entry(plain_id).or_default().offset = 123.0;
    assert!(!core.report_layout());
    assert!(core.frame.queue.is_empty());
    assert_eq!(core.laid_out_tree(leaf_idx).map(f32::to_bits), rect_bits(0.0, 0.0, 40.0, 20.0));
}
