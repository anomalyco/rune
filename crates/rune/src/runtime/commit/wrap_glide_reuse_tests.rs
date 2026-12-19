//! Regression tests verifying `WrapGlide`-eligible memo subtrees stay `ReusedSpan::moved == true`,
//! skip text layout via `clean_text_spans`, preserve `160 -> 560 pt` width-promotion parity via
//! lazy `departing_glides`, and roll back cleanly in `restore_moved_nodes` (`anomalyco/rune#8061`).

use super::*;
use crate::{Cx, El, Env, Runtime, Spring, col, memo, text};

#[test]
fn wrap_glide_memo_keeps_moved_spans_clean_fast_path_and_width_promotion_parity() {
    struct State {
        w: f32,
        tick: u32,
    }

    const SAMPLE: &str = "Streaming table cell text that wraps across multiple lines at narrow column widths and promotes cleanly when widened";
    const SPRING: Spring = Spring::new(0.25, 0.0);

    fn memo_view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("root")
            .w(600.0)
            .h(300.0)
            .child(
                col()
                    .key("col-box")
                    .w(s.w)
                    .reflow_motion(SPRING)
                    .child(memo("glide-cell", 0u32, || {
                        col()
                            .key("cell-wrap")
                            .w_full()
                            .reflow_motion(SPRING)
                            .child(
                                text(SAMPLE)
                                    .key("cell-txt")
                                    .w_full()
                                    .wrap()
                                    .reflow_motion(SPRING)
                                    .glide_wrap(),
                            )
                    })),
            )
            .child(text(format!("tick {}", s.tick)).key("tick"))
    }

    fn fresh_view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("root")
            .w(600.0)
            .h(300.0)
            .child(
                col()
                    .key("col-box")
                    .w(s.w)
                    .reflow_motion(SPRING)
                    .child(
                        col()
                            .key("cell-wrap")
                            .w_full()
                            .reflow_motion(SPRING)
                            .child(
                                text(SAMPLE)
                                    .key("cell-txt")
                                    .w_full()
                                    .wrap()
                                    .reflow_motion(SPRING)
                                    .glide_wrap(),
                            ),
                    ),
            )
            .child(text(format!("tick {}", s.tick)).key("tick"))
    }

    let dt = 1.0 / 60.0;
    let mut rt = Runtime::new(State { w: 160.0, tick: 0 }, memo_view, (600.0, 300.0), Env::new(true, 1.0));
    let mut ref_rt = Runtime::new(State { w: 160.0, tick: 0 }, fresh_view, (600.0, 300.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    ref_rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    ref_rt.frame(0.0);

    // 1. Steady sibling commit keeps `ReusedSpan::moved == true` on the `WrapGlide` memo and skips
    //    its text leaf in `solve_inner` via `clean_text_spans`.
    rt.state.tick = 1;
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    assert!(
        measured.memo_reused.iter().any(|s| s.moved && s.len >= 2),
        "WrapGlide memo must reuse with ReusedSpan::moved == true: {:?}",
        measured.memo_reused.iter().map(|s| (s.len, s.moved)).collect::<Vec<_>>()
    );
    rt.apply(measured, &tx);
    rt.frame(dt);
    rt.update(|s, _| s.tick = 2);
    rt.frame(dt);
    ref_rt.update(|s, _| s.tick = 2);
    ref_rt.frame(dt);
    assert!(
        rt.stats.layout_text_visited_nodes <= 1,
        "moved WrapGlide memo must skip text layout via clean_text_spans, visited {}",
        rt.stats.layout_text_visited_nodes
    );
    assert!(rt.core().commit.apply_scratch.departing_glides.is_empty());
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // 2. Width promotion `160 -> 560 pt` lazily records the departing layout and produces identical
    //    `WrapGlide` motion to an unmemoized reference tree.
    rt.update(|s, _| s.w = 560.0);
    ref_rt.update(|s, _| s.w = 560.0);
    rt.frame(dt);
    ref_rt.frame(dt);
    assert!(rt.core().commit.apply_scratch.departing_glides.is_empty());
    let cell_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("cell-txt")).unwrap().id;
    let ref_id = ref_rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("cell-txt")).unwrap().id;
    assert!(rt.core().motion.wrap_glides.contains_key(&cell_id), "moved memo cell must start WrapGlide");
    assert!(ref_rt.core().motion.wrap_glides.contains_key(&ref_id), "reference cell must start WrapGlide");

    for step in 0..10 {
        rt.frame(dt);
        ref_rt.frame(dt);
        assert_eq!(rt.paint_keep_mismatches(), 0, "step={step}: strict PaintKeep");
        let g1 = rt.core().motion.wrap_glides.get(&cell_id);
        let g2 = ref_rt.core().motion.wrap_glides.get(&ref_id);
        assert_eq!(g1.is_some(), g2.is_some(), "step={step}: glide presence mismatch");
        if let (Some(a), Some(b)) = (g1, g2) {
            assert_eq!(a.size(), b.size(), "step={step}: WrapGlide size diverged");
            assert_eq!(a.ink_size(), b.ink_size(), "step={step}: WrapGlide ink_size diverged");
            assert_eq!(a.offset(0), b.offset(0), "step={step}: WrapGlide offset(0) diverged");
        }
    }

    // 3. Multi-pass rollback (`restore_moved_nodes`) restores a recorded `departing_glides` layout
    //    back onto `old_nodes` and clears the scratch map.
    let mut old_nodes = rt.tree.nodes.clone();
    let idx = old_nodes.iter().position(|n| n.key.as_deref() == Some("cell-txt")).unwrap();
    let orig_layout = old_nodes[idx].glide_layout().expect("settled cell has glide_layout").clone();
    let mut moved_node = Node::take_moved(&mut old_nodes[idx]);
    let mut departing = crate::runtime::motion::tracks::DepartingGlides::default();
    crate::runtime::motion::tracks::record_departing_glide(&mut departing, &moved_node);
    moved_node.set_text_layout(None);
    let mut new_nodes = vec![moved_node];
    let spans = [ReusedSpan { new_start: 0, old_start: idx, len: 1, same_path: true, moved: true }];
    restore_moved_nodes(&mut old_nodes, &mut new_nodes, rt.geom(), rt.geom(), &spans, &mut departing);
    assert!(departing.is_empty(), "restore_moved_nodes must clear departing_glides");
    let restored = old_nodes[idx].glide_layout().expect("restored node keeps original glide_layout");
    assert!(std::rc::Rc::ptr_eq(restored, &orig_layout));
}
