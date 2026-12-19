#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use super::super::propagate_placed_subtree;
use super::{Node, deferred_span_fast_copies, reset_deferred_span_fast_copies};
use crate::runtime::MRect;
use crate::{Align, Cx, El, Env, Runtime, ScrollSpec, Side, col, el, row, text};

#[test]
fn deferred_offscreen_rows_fast_copy_across_width_and_height_resize_and_scroll() {
    const ROWS: usize = 96;
    struct S {
        tick: u32,
        row_h: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let hdr = format!("tick-{}", s.tick);
        col().key("root").w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .scroll(ScrollSpec::default())
                .child(col().key("list").w_full().children((0..ROWS).map(|i| {
                    let label = if i == 0 {
                        hdr.clone()
                    } else {
                        format!("row-{i:03}")
                    };
                    let h = if i == 1 { s.row_h } else { 32.0 };
                    row()
                        .key(format!("r{i}"))
                        .w_full()
                        .h(h)
                        .child(text(label))
                        .child(text("steady-col"))
                }))),
        )
    }

    let mut culled = Runtime::new(
        S { tick: 0, row_h: 32.0 },
        view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    let mut unculled = Runtime::new(
        S { tick: 0, row_h: 32.0 },
        view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    unculled.core_mut().commit.eager_scroll_cull.disable_for_test = true;

    culled.frame(0.0);
    unculled.frame(0.0);

    assert!(
        culled.core().tree.nodes.iter().any(|n| n.deferred_offscreen()),
        "expected offscreen rows to be deferred on culled runtime"
    );

    // 1. Width resize + rebuild: deferred children reuse via plain_reuse (with DEFERRED_OFFSCREEN
    //    masked) and fast-copy through `copy_deferred_span_children` while keeping text layouts
    //    unmaterialized offscreen.
    for (step, w) in [(1u32, 740.0f32), (2u32, 520.0f32)] {
        reset_deferred_span_fast_copies();
        culled.set_viewport((w, 240.0), 1.0);
        unculled.set_viewport((w, 240.0), 1.0);
        culled.update(|s, tx| {
            s.tick = step;
            tx.instant();
        });
        unculled.update(|s, tx| {
            s.tick = step;
            tx.instant();
        });
        culled.frame(f64::from(step) / 60.0);
        unculled.frame(f64::from(step) / 60.0);

        assert!(
            deferred_span_fast_copies() > 0,
            "width resize step {step} must execute copy_deferred_span_children fast path"
        );

        for (i, (cn, un)) in culled
            .core()
            .tree
            .nodes
            .iter()
            .zip(unculled.core().tree.nodes.iter())
            .enumerate()
        {
            assert_eq!(cn.path, un.path);
            if cn.deferred_offscreen() {
                assert_eq!(culled.node_local_of(cn), MRect::ZERO);
                assert!(
                    cn.text_layout().is_none(),
                    "deferred offscreen leaf {} must not materialize text layout",
                    cn.path
                );
                let pt = culled.node_target(cn.parent().unwrap());
                assert_eq!(culled.node_target(i), [pt[0], pt[1], pt[0], pt[1]]);
            } else {
                assert_eq!(culled.node_local_of(cn), unculled.node_local_of(un), "local mismatch at {}", cn.path);
                assert_eq!(culled.node_target(i), unculled.node_target(i), "target mismatch at {}", cn.path);
            }
        }
    }

    // 2. Height change on an upper row shifts downstream rows' y origins (`target[1]` changes):
    //    every offscreen row still lands at bit-exact outer geometry and deferred children update
    //    their canonical target origin to the shifted parent.
    culled.update(|s, tx| {
        s.tick = 3;
        s.row_h = 48.0;
        tx.instant();
    });
    unculled.update(|s, tx| {
        s.tick = 3;
        s.row_h = 48.0;
        tx.instant();
    });
    culled.frame(3.0 / 60.0);
    unculled.frame(3.0 / 60.0);
    for (i, (cn, un)) in culled
        .core()
        .tree
        .nodes
        .iter()
        .zip(unculled.core().tree.nodes.iter())
        .enumerate()
    {
        if cn.deferred_offscreen() {
            assert_eq!(culled.node_local_of(cn), MRect::ZERO);
            let pt = culled.node_target(cn.parent().unwrap());
            assert_eq!(culled.node_target(i), [pt[0], pt[1], pt[0], pt[1]]);
        } else {
            assert_eq!(culled.node_local_of(cn), unculled.node_local_of(un), "shifted local mismatch at {}", cn.path);
            assert_eq!(culled.node_target(i), unculled.node_target(i), "shifted target mismatch at {}", cn.path);
        }
    }

    // 3. Scroll far down into previously deferred rows and verify exact layout & text materialization.
    let vp_id = culled
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("vp"))
        .unwrap()
        .id;
    let vp_id_u = unculled
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("vp"))
        .unwrap()
        .id;
    culled.core_mut().scroll.scrolls.entry(vp_id).or_default().offset = 2400.0;
    unculled.core_mut().scroll.scrolls.entry(vp_id_u).or_default().offset = 2400.0;
    culled.core_mut().materialize_eager_scroll_culls();
    culled.frame(4.0 / 60.0);
    unculled.frame(4.0 / 60.0);

    let r80_idx = culled
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("r80"))
        .unwrap();
    let r80_u_idx = unculled
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("r80"))
        .unwrap();
    for offset in 0..=2 {
        let cn = &culled.core().tree.nodes[r80_idx + offset];
        let un = &unculled.core().tree.nodes[r80_u_idx + offset];
        assert!(!cn.deferred_offscreen());
        assert_eq!(culled.node_local_of(cn), unculled.node_local_of(un), "materialized local mismatch at {}", cn.path);
        assert_eq!(culled.node_target(r80_idx + offset), unculled.node_target(r80_u_idx + offset), "materialized target mismatch at {}", cn.path);
        assert_eq!(cn.text_layout().is_some(), un.text_layout().is_some());
    }
}
#[test]
fn relayout_width_resize_skips_deferred_rows_and_scroll_materializes_exact_width() {
    const ROWS: usize = 96;
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("root").w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .scroll(ScrollSpec::default())
                .child(col().key("list").w_full().children((0..ROWS).map(|i| {
                    row()
                        .key(format!("r{i}"))
                        .w_full()
                        .h(32.0)
                        .child(text(format!("row-{i:03}")))
                        .child(text("steady-col"))
                }))),
        )
    }

    let mut culled = Runtime::new((), view, (600.0, 240.0), Env::new(true, 1.0));
    let mut unculled = Runtime::new((), view, (600.0, 240.0), Env::new(true, 1.0));
    unculled.core_mut().commit.eager_scroll_cull.disable_for_test = true;
    culled.set_paint_keep_copies(true);
    unculled.set_paint_keep_copies(true);

    culled.frame(0.0);
    unculled.frame(0.0);

    for (step, w) in [(1usize, 820.0f32), (2, 540.0), (3, 820.0)] {
        culled.set_viewport((w, 240.0), 1.0);
        unculled.set_viewport((w, 240.0), 1.0);
        culled.frame(step as f64 / 60.0);
        unculled.frame(step as f64 / 60.0);

        for (i, (cn, un)) in culled
            .core()
            .tree
            .nodes
            .iter()
            .zip(unculled.core().tree.nodes.iter())
            .enumerate()
        {
            if cn.deferred_offscreen() {
                assert_eq!(culled.node_local_of(cn), MRect::ZERO);
                assert!(cn.text_layout().is_none());
            } else {
                assert_eq!(culled.node_local_of(cn), unculled.node_local_of(un), "relayout step {step} local mismatch at {}", cn.path);
                assert_eq!(culled.node_target(i), unculled.node_target(i), "relayout step {step} target mismatch at {}", cn.path);
            }
        }
    }

    // Scroll far into previously deferred rows after width resizes: Scene frame, paint.drawn,
    // layout, and text must materialize at the exact current 820 px width.
    let vp_c = culled.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("vp")).unwrap().id;
    let vp_u = unculled.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("vp")).unwrap().id;
    culled.core_mut().scroll.scrolls.entry(vp_c).or_default().offset = 2400.0;
    unculled.core_mut().scroll.scrolls.entry(vp_u).or_default().offset = 2400.0;
    culled.core_mut().materialize_eager_scroll_culls();
    culled.frame(4.0 / 60.0);
    unculled.frame(4.0 / 60.0);

    let r80_c = culled.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("r80")).unwrap();
    let r80_u = unculled.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("r80")).unwrap();
    let r80_id = culled.core().tree.nodes[r80_c].id;
    assert_eq!(culled.node_local(r80_c).w, 820.0);
    assert_eq!(
        culled.core().scene.get(r80_id, rune_motion::prop::FRAME).map(|r| r.w),
        Some(820.0),
        "materialized row Scene frame must reflect resized 820 px width"
    );
    assert_eq!(culled.core().paint.drawn[r80_c][2], 820.0);
    for off in 0..=2 {
        let cn = &culled.core().tree.nodes[r80_c + off];
        let un = &unculled.core().tree.nodes[r80_u + off];
        assert!(!cn.deferred_offscreen());
        assert_eq!(culled.node_local_of(cn), unculled.node_local_of(un));
        assert_eq!(culled.node_target(r80_c + off), unculled.node_target(r80_u + off));
        assert_eq!(cn.text_layout().is_some(), un.text_layout().is_some());
    }
}

#[test]
fn deferred_offscreen_text_skips_shape_key_and_keys_on_materialize() {
    const ROWS: usize = 96;
    struct S { tick: u32 }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .scroll(ScrollSpec::default())
                .child(col().key("list").w_full().children((0..ROWS).map(|i| {
                    row()
                        .key(format!("r{i}"))
                        .w_full()
                        .h(32.0)
                        .child(text(format!("row-{i:03}")))
                        .child(text(format!("tick-{}", s.tick)))
                }))),
        )
    }

    let mut culled = Runtime::new(S { tick: 0 }, view, (600.0, 240.0), Env::new(true, 1.0));
    let mut unculled = Runtime::new(S { tick: 0 }, view, (600.0, 240.0), Env::new(true, 1.0));
    unculled.core_mut().commit.eager_scroll_cull.disable_for_test = true;
    culled.frame(0.0);
    unculled.frame(0.0);

    culled.update(|s, tx| { s.tick = 1; tx.instant(); });
    unculled.update(|s, tx| { s.tick = 1; tx.instant(); });
    culled.frame(1.0 / 60.0);
    unculled.frame(1.0 / 60.0);

    let r80_c = culled.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("r80")).unwrap();
    {
        let meta = &culled.core().tree.nodes[r80_c + 2];
        assert!(meta.deferred_offscreen());
        assert!(
            meta.text_spec().unwrap().shape().is_none(),
            "mutated offscreen deferred text leaf should defer shape_key hashing"
        );
    }

    // Scroll to r80: materialization must key shape_key and match unculled geometry bit-for-bit.
    let vp_c = culled.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("vp")).unwrap().id;
    let vp_u = unculled.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("vp")).unwrap().id;
    culled.core_mut().scroll.scrolls.entry(vp_c).or_default().offset = 2400.0;
    unculled.core_mut().scroll.scrolls.entry(vp_u).or_default().offset = 2400.0;
    culled.core_mut().materialize_eager_scroll_culls();
    culled.frame(2.0 / 60.0);
    unculled.frame(2.0 / 60.0);

    let r80_u = unculled.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("r80")).unwrap();
    let meta_c = &culled.core().tree.nodes[r80_c + 2];
    let meta_u = &unculled.core().tree.nodes[r80_u + 2];
    assert!(!meta_c.deferred_offscreen());
    assert_eq!(meta_c.text_spec().unwrap().shape(), meta_u.text_spec().unwrap().shape());
    assert_eq!(culled.node_local_of(meta_c), unculled.node_local_of(meta_u));
    assert_eq!(culled.node_target(r80_c + 2), unculled.node_target(r80_u + 2));
}
#[test]
fn ancestor_memo_span_wakeup_lands_exact_scene_width_after_resize() {
    const ROWS: usize = 96;
    struct S {
        tick: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let header = text(format!("hdr-{}", s.tick));
        let body = crate::memo("list-memo", 0u32, || {
            col()
                .w_full()
                .grow(1.0)
                .scroll(ScrollSpec::default())
                .child(col().key("list").w_full().children((0..ROWS).map(|i| {
                    row()
                        .key(format!("r{i}"))
                        .w_full()
                        .h(32.0)
                        .child(text(format!("row-{i:03}")))
                        .child(text("steady-col"))
                })))
        });
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(header)
            .child(body)
    }

    let mut rt = Runtime::new(S { tick: 0 }, view, (600.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let r80 = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("r80"))
        .unwrap();
    assert!(
        rt.core().tree.nodes[r80 + 1].deferred_offscreen(),
        "r80 children must start deferred offscreen"
    );

    // 1. Width-only Relayout resize: offscreen row r80 updates `local.w` to 820 while deferring
    //    its Scene frame update.
    rt.set_viewport((820.0, 240.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.node_local(r80).w, 820.0);

    // 2. Rebuild where `list-memo` reuses the entire list as ONE ancestor ReusedSpan while r80
    //    wakes up via scroll_to_y inside the same commit: `clean_apply_spans` must not skip r80's
    //    waking root, so `Scene` lands exact width 820.0 immediately.
    rt.update(|s, tx| {
        s.tick = 1;
        tx.scroll_to_y("list-memo", 2400.0);
        tx.instant();
    });
    rt.frame(2.0 / 60.0);

    let r80_now = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("r80"))
        .unwrap();
    let r80_id = rt.core().tree.nodes[r80_now].id;
    assert!(!rt.core().tree.nodes[r80_now + 1].deferred_offscreen());
    assert_eq!(rt.node_local(r80_now).w, 820.0);
    assert_eq!(
        rt.core()
            .scene
            .get(r80_id, rune_motion::prop::FRAME)
            .map(|r| r.w),
        Some(820.0),
        "waking row root inside ancestor memo span must land exact 820 px Scene frame"
    );
    assert_eq!(rt.core().paint.drawn[r80_now][2], 820.0);
}

#[test]
fn isolated_splice_shifting_list_with_equal_node_count_keeps_relayout_sound() {
    const ROWS: usize = 96;
    struct S {
        header_reg: crate::RetainedRegion,
        footer_reg: crate::RetainedRegion,
        header_n: usize,
        footer_n: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let header = row().key("hdr").size(600.0, 20.0).retained(&s.header_reg, |s: &S, _| {
            row()
                .w_full()
                .h_full()
                .children((0..s.header_n).map(|i| crate::el().key(format!("h{i}")).size(10.0, 10.0)))
        });
        let list = col()
            .key("vp")
            .w_full()
            .grow(1.0)
            .scroll(ScrollSpec::default())
            .child(col().key("list").w_full().children((0..ROWS).map(|i| {
                row()
                    .key(format!("r{i}"))
                    .w_full()
                    .h(32.0)
                    .child(text(format!("row-{i:03}")))
                    .child(text("steady-col"))
            })));
        let footer = row().key("ftr").size(600.0, 20.0).retained(&s.footer_reg, |s: &S, _| {
            row()
                .w_full()
                .h_full()
                .children((0..s.footer_n).map(|i| crate::el().key(format!("f{i}")).size(10.0, 10.0)))
        });
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(header)
            .child(list)
            .child(footer)
    }

    let make = |disable_cull: bool| {
        let mut rt = Runtime::new(
            S {
                header_reg: crate::RetainedRegion::new(),
                footer_reg: crate::RetainedRegion::new(),
                header_n: 4,
                footer_n: 1,
            },
            view,
            (600.0, 280.0),
            Env::new(true, 1.0),
        );
        rt.core_mut().commit.eager_scroll_cull.disable_for_test = disable_cull;
        rt.frame(0.0);
        rt
    };

    let mut culled = make(false);
    let mut unculled = make(true);
    let len_before = culled.core().tree.nodes.len();
    let list_before = culled
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("list"))
        .unwrap();

    // Isolated RetainedRegion splice removing 2 nodes before `list` and adding 2 after `list`
    // keeps `nodes.len()` identical while shifting `list_idx` by -2.
    for rt in [&mut culled, &mut unculled] {
        rt.update_retained(|s, tx| {
            s.header_n = 2;
            s.footer_n = 3;
            s.header_reg.invalidate();
            s.footer_reg.invalidate();
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }

    assert_eq!(culled.core().tree.nodes.len(), len_before);
    let list_after = culled
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("list"))
        .unwrap();
    assert_eq!(list_after + 2, list_before, "expected list_idx to shift by -2");

    // Immediate Relayout resize must never reuse stale pre-splice RowSpan indices.
    culled.set_viewport((820.0, 280.0), 1.0);
    unculled.set_viewport((820.0, 280.0), 1.0);
    culled.frame(2.0 / 60.0);
    unculled.frame(2.0 / 60.0);

    assert_eq!(culled.core().tree.nodes.len(), unculled.core().tree.nodes.len());
    for (i, (cn, un)) in culled
        .core()
        .tree
        .nodes
        .iter()
        .zip(unculled.core().tree.nodes.iter())
        .enumerate()
    {
        assert_eq!(cn.path, un.path);
        if cn.deferred_offscreen() {
            assert_eq!(culled.node_local_of(cn), MRect::ZERO);
        } else {
            assert_eq!(culled.node_local_of(cn), unculled.node_local_of(un), "local mismatch at {}", cn.path);
            assert_eq!(culled.node_target(i), unculled.node_target(i), "target mismatch at {}", cn.path);
        }
    }
}

fn node_idx(nodes: &[Node], key: &str) -> usize {
    nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key:?}"))
}

fn resolved_anchor_of(n: &Node) -> Option<(Side, Align)> {
    n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.resolved_anchor)
}
fn set_target_rect(nodes: &mut [Node], taffy: &crate::runtime::LayoutEngine, ov: &mut crate::runtime::HashMap<crate::runtime::NodeId, MRect>, orig: &mut [[f32; 2]], i: usize, r: [f32; 4]) {
    let l = crate::runtime::types::NodeGeom::with_overrides(taffy, ov).local(nodes, i);
    orig[i] = [r[0], r[1]];
    crate::runtime::types::set_local_override(ov, &mut nodes[i], MRect::new(l.x, l.y, r[2] - r[0], r[3] - r[1]));
}

#[test]
fn suppressed_and_cyclic_deferred_overlays_and_nested_anchors_propagate_subtrees() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let early = el().key("early").absolute(100.0, 100.0).size(80.0, 20.0);
        let nested = col()
            .key("nested")
            .size(40.0, 20.0)
            .child(el().key("nested-child").absolute(3.0, 4.0).size(10.0, 8.0))
            .anchored("early", Side::Right, Align::Start, 4.0);
        let outer = col()
            .key("outer")
            .size(120.0, 80.0)
            .child(nested)
            .child(el().key("outer-child").absolute(10.0, 15.0).size(20.0, 10.0))
            .anchored("mid-trig", Side::Bottom, Align::Start, 6.0);
        let overflow_pop = col()
            .key("overflow-pop")
            .size(10.0, 10.0)
            .child(el().key("overflow-child").absolute(7.0, 9.0).size(12.0, 6.0))
            .anchored_rect([0.0, 0.0, 2e38, 20.0], Side::Right, Align::Start, 2e38)
            .anchored_in("late");
        let cyc_nested = col()
            .key("cyc-nested")
            .size(40.0, 20.0)
            .child(el().key("cyc-nested-child").absolute(2.0, 3.0).size(8.0, 6.0))
            .anchored("early", Side::Right, Align::Start, 4.0);
        let cyc_a = col()
            .key("cyc-a")
            .size(80.0, 40.0)
            .child(cyc_nested)
            .child(el().key("cyc-a-trig").absolute(6.0, 8.0).size(14.0, 10.0))
            .anchored("cyc-b-trig", Side::Bottom, Align::Start, 4.0);
        let cyc_b = col()
            .key("cyc-b")
            .size(80.0, 40.0)
            .child(el().key("cyc-b-trig").absolute(11.0, 13.0).size(16.0, 12.0))
            .anchored("cyc-a-trig", Side::Bottom, Align::Start, 4.0);
        let host = col()
            .key("host")
            .absolute(50.0, 60.0)
            .size(400.0, 400.0)
            .child(outer)
            .child(overflow_pop)
            .child(cyc_a)
            .child(cyc_b);
        let mid = col()
            .key("mid")
            .size(100.0, 40.0)
            .child(el().key("mid-trig").absolute(10.0, 10.0).size(30.0, 12.0))
            .anchored("late", Side::Bottom, Align::Start, 4.0);
        let late = el().key("late").absolute(300.0, 200.0).size(60.0, 20.0);
        col()
            .size(800.0, 600.0)
            .child(early)
            .child(host)
            .child(mid)
            .child(late)
    }

    let mut rt = Runtime::new((), view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let base = rt.core().tree.nodes.clone();
    let outer_i = node_idx(&base, "outer");
    let outer_child_i = node_idx(&base, "outer-child");
    let nested_i = node_idx(&base, "nested");
    let nested_child_i = node_idx(&base, "nested-child");
    let overflow_i = node_idx(&base, "overflow-pop");
    let overflow_child_i = node_idx(&base, "overflow-child");
    let cyc_a_i = node_idx(&base, "cyc-a");
    let cyc_a_trig_i = node_idx(&base, "cyc-a-trig");
    let cyc_nested_i = node_idx(&base, "cyc-nested");
    let cyc_nested_child_i = node_idx(&base, "cyc-nested-child");
    let cyc_b_i = node_idx(&base, "cyc-b");
    let cyc_b_trig_i = node_idx(&base, "cyc-b-trig");
    let late_i = node_idx(&base, "late");

    // 1. `nested` resolves on pass 1 while `outer` waits on `mid`; when `outer` lands on pass 2,
    //    `nested` keeps its target/subtree and resyncs `local` while `outer-child` moves with `outer`.
    assert_eq!(rt.node_target(outer_i), [310.0, 252.0, 430.0, 332.0]);
    assert_eq!(rt.node_local(outer_i), MRect::new(260.0, 192.0, 120.0, 80.0));
    assert_eq!(resolved_anchor_of(&base[outer_i]), Some((Side::Bottom, Align::Start)));
    assert_eq!(rt.node_target(nested_i), [184.0, 100.0, 224.0, 120.0]);
    assert_eq!(rt.node_local(nested_i), MRect::new(-126.0, -152.0, 40.0, 20.0));
    assert_eq!(rt.node_target(nested_child_i), [187.0, 104.0, 197.0, 112.0]);
    assert_eq!(resolved_anchor_of(&base[nested_i]), Some((Side::Right, Align::Start)));
    assert_eq!(rt.node_target(outer_child_i), [320.0, 267.0, 340.0, 277.0]);
    assert_eq!(rt.node_target(overflow_i), [0.0; 4]);
    assert_eq!(rt.node_local(overflow_i), MRect::new(0.0, 0.0, 10.0, 10.0));
    assert_eq!(resolved_anchor_of(&base[overflow_i]), None);
    assert_eq!(rt.node_target(overflow_child_i), [7.0, 9.0, 19.0, 15.0]);
    assert_eq!(rt.node_target(cyc_a_i), [0.0; 4]);
    assert_eq!(rt.node_local(cyc_a_i), MRect::new(0.0, 0.0, 80.0, 40.0));
    assert_eq!(resolved_anchor_of(&base[cyc_a_i]), None);
    assert_eq!(rt.node_target(cyc_a_trig_i), [6.0, 8.0, 20.0, 18.0]);
    assert_eq!(rt.node_target(cyc_nested_i), [184.0, 100.0, 224.0, 120.0]);
    assert_eq!(rt.node_local(cyc_nested_i), MRect::new(184.0, 100.0, 40.0, 20.0));
    assert_eq!(rt.node_target(cyc_nested_child_i), [186.0, 103.0, 194.0, 109.0]);
    assert_eq!(resolved_anchor_of(&base[cyc_nested_i]), Some((Side::Right, Align::Start)));
    assert_eq!(rt.node_target(cyc_b_i), [0.0; 4]);
    assert_eq!(rt.node_local(cyc_b_i), MRect::new(0.0, 0.0, 80.0, 40.0));
    assert_eq!(resolved_anchor_of(&base[cyc_b_i]), None);
    assert_eq!(rt.node_target(cyc_b_trig_i), [11.0, 13.0, 27.0, 25.0]);
    let (base_ov, base_orig) = (rt.core().tree.local_overrides.clone(), rt.core().tree.root_origins.clone());
    // 4. Direct deferred suppression paths: invalid explicit rect, non-finite target, and non-finite size.
    {
        let (core, app) = rt.split_mut();
        let (mut m, _text) = core.measurement(&app, false);
        let taffy = std::mem::replace(m.layout, crate::runtime::LayoutEngine::with_capacity(0));
        let mut bad_rect = base.clone();
        (m.next_overrides, m.next_origins) = (base_ov.clone(), base_orig.clone());
        bad_rect[outer_i].cold_mut().rare_mut().above.as_mut().unwrap().rect = Some([f32::NAN, 0.0, 10.0, 10.0]);
        m.place_deferred(&taffy, &mut bad_rect, &mut vec![(outer_i, None, None)]);
        let g = m.curr_geom(&taffy);
        assert_eq!(g.target(&bad_rect, outer_i), [0.0; 4]);
        assert_eq!(g.local(&bad_rect, outer_i), MRect::new(0.0, 0.0, 120.0, 80.0));
        assert_eq!(resolved_anchor_of(&bad_rect[outer_i]), None);
        assert_eq!(g.target(&bad_rect, outer_child_i), [10.0, 15.0, 30.0, 25.0]);
        assert_eq!(g.target(&bad_rect, nested_i), [184.0, 100.0, 224.0, 120.0]);
        assert_eq!(g.local(&bad_rect, nested_i), MRect::new(184.0, 100.0, 40.0, 20.0));
        assert_eq!(g.target(&bad_rect, nested_child_i), [187.0, 104.0, 197.0, 112.0]);
        let mut bad_target = base.clone();
        (m.next_overrides, m.next_origins) = (base_ov.clone(), base_orig.clone());
        m.next_origins[late_i][0] = f32::NAN;
        m.place_deferred(&taffy, &mut bad_target, &mut vec![(outer_i, Some(late_i), None)]);
        let g = m.curr_geom(&taffy);
        assert_eq!(g.target(&bad_target, outer_i), [0.0; 4]);
        assert_eq!(g.local(&bad_target, outer_i), MRect::new(0.0, 0.0, 120.0, 80.0));
        assert_eq!(g.target(&bad_target, outer_child_i), [10.0, 15.0, 30.0, 25.0]);
        assert_eq!(g.local(&bad_target, nested_i), MRect::new(184.0, 100.0, 40.0, 20.0));
        let mut bad_size = base.clone();
        (m.next_overrides, m.next_origins) = (base_ov.clone(), base_orig.clone());
        let ol = m.curr_geom(&taffy).local(&bad_size, outer_i);
        crate::runtime::types::set_local_override(&mut m.next_overrides, &mut bad_size[outer_i], MRect::new(ol.x, ol.y, f32::INFINITY, ol.h));
        m.place_deferred(&taffy, &mut bad_size, &mut vec![(outer_i, Some(late_i), None)]);
        let g = m.curr_geom(&taffy);
        assert_eq!(g.target(&bad_size, outer_i), [0.0; 4]);
        assert_eq!(g.local(&bad_size, outer_i), MRect::new(0.0, 0.0, 0.0, 80.0));
        assert_eq!(g.target(&bad_size, outer_child_i), [10.0, 15.0, 30.0, 25.0]);
        assert_eq!(g.local(&bad_size, nested_i), MRect::new(184.0, 100.0, 40.0, 20.0));
        *m.layout = taffy;
    }
    // 5. Non-finite resynced `lx`/`ly` on a resolved nested `above` overlay clears it and propagates.
    let (mut lx_overflow, mut lx_ov, mut lx_orig) = (base.clone(), base_ov, base_orig);
    lx_orig[outer_i] = [-2e38, 10.0];
    lx_orig[nested_i] = [2e38, 100.0];
    lx_orig[nested_child_i] = [999.0, 999.0];
    propagate_placed_subtree(&mut lx_overflow, &rt.core().commit.layout, &mut lx_ov, &mut lx_orig, outer_i);
    let lxg = crate::runtime::types::NodeGeom::with_overrides(&rt.core().commit.layout, &lx_ov).with_origins(&lx_orig);
    assert_eq!(resolved_anchor_of(&lx_overflow[nested_i]), None);
    assert_eq!(lxg.target(&lx_overflow, nested_i), [0.0; 4]);
    assert_eq!(lxg.local(&lx_overflow, nested_i), MRect::new(0.0, 0.0, 40.0, 20.0));
    assert_eq!(lxg.target(&lx_overflow, nested_child_i), [3.0, 4.0, 13.0, 12.0]);
    assert_eq!(lxg.target(&lx_overflow, outer_child_i), [-2e38, 25.0, -2e38, 35.0]);
}

#[test]
fn place_span_y_preserves_nested_anchored_overlays_and_guards_non_finite_targets() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let anchor = el().key("anchor").absolute(300.0, 40.0).size(60.0, 20.0);
        let nested = col()
            .key("nested")
            .size(40.0, 20.0)
            .child(el().key("nested-child").absolute(4.0, 5.0).size(10.0, 8.0))
            .anchored("anchor", Side::Bottom, Align::Start, 4.0);
        let unresolved = col()
            .key("unresolved")
            .size(30.0, 16.0)
            .child(el().key("unresolved-child").absolute(2.0, 3.0).size(8.0, 6.0))
            .anchored("missing-anchor", Side::Bottom, Align::Start, 4.0);
        let span = col()
            .key("span")
            .absolute(20.0, 10.0)
            .size(100.0, 30.0)
            .span_y_of("body")
            .child(nested)
            .child(unresolved)
            .child(el().key("span-child").absolute(6.0, 8.0).size(20.0, 12.0));
        let body = el().key("body").absolute(140.0, 180.0).size(80.0, 50.0);
        let host = col()
            .key("host")
            .absolute(15.0, 25.0)
            .size(500.0, 400.0)
            .child(anchor)
            .child(span)
            .child(body);
        col().size(800.0, 600.0).child(host)
    }

    let rect_bits = |r: MRect| [r.x.to_bits(), r.y.to_bits(), r.w.to_bits(), r.h.to_bits()];

    let mut rt = Runtime::new((), view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let base = rt.core().tree.nodes.clone();
    let host_i = node_idx(&base, "host");
    let span_i = node_idx(&base, "span");
    let span_child_i = node_idx(&base, "span-child");
    let nested_i = node_idx(&base, "nested");
    let nested_child_i = node_idx(&base, "nested-child");
    let unresolved_i = node_idx(&base, "unresolved");
    let unresolved_child_i = node_idx(&base, "unresolved-child");
    let body_i = node_idx(&base, "body");

    // 1. Initial `place_span_y` shifts `span` and `span-child` while skipping nested `above`
    //    subtrees and resyncing the resolved nested overlay's `local` offset.
    let base_span_l = rt.node_local(span_i);
    let base_nested_l = rt.node_local(nested_i);
    assert_eq!(base_span_l, MRect::new(20.0, 180.0, 100.0, 50.0));
    let (base_span_t, base_sc_t, base_nested_t) = (rt.node_target(span_i), rt.node_target(span_child_i), rt.node_target(nested_i));
    assert_eq!(base_span_t, [35.0, 205.0, 135.0, 255.0]);
    assert_eq!(base_sc_t, [41.0, 213.0, 61.0, 225.0]);
    assert_eq!(base_nested_t, [315.0, 89.0, 355.0, 109.0]);
    assert_eq!(base_nested_l, MRect::new(280.0, -116.0, 40.0, 20.0));
    assert_eq!(rt.node_target(nested_child_i), [319.0, 94.0, 329.0, 102.0]);
    assert_eq!(resolved_anchor_of(&base[nested_i]), Some((Side::Bottom, Align::Start)));
    assert_eq!(rt.node_local(unresolved_i), MRect::new(0.0, 0.0, 30.0, 16.0));
    assert_eq!(rt.node_target(unresolved_i), [0.0; 4]);
    assert_eq!(rt.node_target(unresolved_child_i), [2.0, 3.0, 10.0, 9.0]);
    assert_eq!(resolved_anchor_of(&base[unresolved_i]), None);
    let (base_ov, base_orig) = (rt.core().tree.local_overrides.clone(), rt.core().tree.root_origins.clone());
    let (core, app) = rt.split_mut();
    let (mut m, _text) = core.measurement(&app, false);
    let taffy = std::mem::replace(m.layout, crate::runtime::LayoutEngine::with_capacity(0));
    // 2. Non-finite `py`/`y0`/`y1` or overflowing `h`/`ly` leave `span` and its subtree untouched.
    for (py, y0, y1) in [
        (f32::NAN, 205.0, 255.0), (f32::INFINITY, 205.0, 255.0), (25.0, f32::NAN, 255.0),
        (25.0, f32::NEG_INFINITY, 255.0), (25.0, 205.0, f32::NAN), (25.0, 205.0, f32::INFINITY),
        (0.0, -2e38, 2e38), (-2e38, 2e38, 2e38), (2e38, -2e38, -2e38),
    ] {
        let mut nodes = base.clone();
        (m.next_overrides, m.next_origins) = (base_ov.clone(), base_orig.clone());
        m.next_origins[host_i][1] = py;
        let bl = m.curr_geom(&taffy).local(&nodes, body_i);
        m.next_origins[body_i][1] = y0;
        crate::runtime::types::set_local_override(&mut m.next_overrides, &mut nodes[body_i], MRect::new(bl.x, bl.y, bl.w, y1 - y0));
        m.place_span_y(&taffy, &mut nodes, span_i);
        let g = m.curr_geom(&taffy);
        assert_eq!(rect_bits(g.local(&nodes, span_i)), rect_bits(base_span_l), "py={py} y0={y0} y1={y1}");
        assert_eq!(g.target(&nodes, span_i).map(f32::to_bits), base_span_t.map(f32::to_bits), "py={py} y0={y0} y1={y1}");
        assert_eq!(g.target(&nodes, span_child_i).map(f32::to_bits), base_sc_t.map(f32::to_bits));
        assert_eq!(rect_bits(g.local(&nodes, nested_i)), rect_bits(base_nested_l));
        assert_eq!(g.target(&nodes, nested_i).map(f32::to_bits), base_nested_t.map(f32::to_bits));
    }
    // 3. Fractional moves recompute from parent origin to 0 ULP, and NaN/huge prior `y0` recover cleanly.
    let mut frac = base.clone();
    (m.next_overrides, m.next_origins) = (base_ov.clone(), base_orig.clone());
    m.next_origins[span_i][1] = 10.0;
    let scl = m.curr_geom(&taffy).local(&frac, span_child_i);
    crate::runtime::types::set_local_override(&mut m.next_overrides, &mut frac[span_child_i], MRect::new(scl.x, 1.0, scl.w, 10.0));
    (m.next_origins[span_child_i], m.next_origins[host_i][1]) = ([999.0; 2], 0.0);
    let bl = m.curr_geom(&taffy).local(&frac, body_i);
    m.next_origins[body_i][1] = 60.1_f32;
    crate::runtime::types::set_local_override(&mut m.next_overrides, &mut frac[body_i], MRect::new(bl.x, bl.y, bl.w, 100.1_f32 - 60.1_f32));
    m.place_span_y(&taffy, &mut frac, span_i);
    let (expected_y, sct) = (60.1_f32 + 1.0_f32, m.curr_geom(&taffy).target(&frac, span_child_i));
    assert_eq!(sct[1].to_bits(), expected_y.to_bits());
    assert_eq!(sct[3].to_bits(), (expected_y + 10.0_f32).to_bits());
    let mut from_nan = base.clone();
    (m.next_overrides, m.next_origins) = (base_ov.clone(), base_orig.clone());
    (m.next_origins[span_i][1], m.next_origins[span_child_i]) = (f32::NAN, [f32::NAN; 2]);
    m.place_span_y(&taffy, &mut from_nan, span_i);
    assert_eq!(m.curr_geom(&taffy).target(&from_nan, span_i), [35.0, 205.0, 135.0, 255.0]);
    assert_eq!(m.curr_geom(&taffy).target(&from_nan, span_child_i), [41.0, 213.0, 61.0, 225.0]);
    // 4. Huge finite jump where `ly` overflows clears the resolved nested overlay and propagates into it.
    let mut ly_overflow = base.clone();
    (m.next_overrides, m.next_origins) = (base_ov.clone(), base_orig.clone());
    (m.next_origins[span_i][1], m.next_origins[host_i][1], m.next_origins[body_i][1]) = (-2e38, 2e38, 2e38);
    (m.next_origins[nested_i], m.next_origins[nested_child_i], m.next_origins[span_child_i]) = ([315.0, -2e38], [777.0; 2], [0.0; 2]);
    m.place_span_y(&taffy, &mut ly_overflow, span_i);
    let g = m.curr_geom(&taffy);
    assert_eq!(resolved_anchor_of(&ly_overflow[nested_i]), None);
    assert_eq!(g.target(&ly_overflow, nested_i), [0.0; 4]);
    assert_eq!(g.local(&ly_overflow, nested_i), MRect::new(0.0, 0.0, 40.0, 20.0));
    assert_eq!(g.target(&ly_overflow, nested_child_i), [4.0, 5.0, 14.0, 13.0]);
    assert_eq!(g.target(&ly_overflow, span_child_i), [41.0, 2e38, 61.0, 2e38]);
    // 5. Same-bit `y0` skips propagation; `0.0` -> `-0.0` propagates bit-exact origin to deferred children.
    let mut same_y = base.clone();
    (m.next_overrides, m.next_origins) = (base_ov.clone(), base_orig.clone());
    let bl = m.curr_geom(&taffy).local(&same_y, body_i);
    crate::runtime::types::set_local_override(&mut m.next_overrides, &mut same_y[body_i], MRect::new(bl.x, bl.y, bl.w, 260.0 - base_orig[body_i][1]));
    set_target_rect(&mut same_y, &taffy, &mut m.next_overrides, &mut m.next_origins, span_child_i, [1.0, 2.0, 3.0, 4.0]);
    m.place_span_y(&taffy, &mut same_y, span_i);
    let g = m.curr_geom(&taffy);
    assert_eq!((g.h(&same_y[span_i]), g.target(&same_y, span_i)[3]), (55.0, 260.0));
    assert_eq!(g.target(&same_y, span_child_i), [1.0, 2.0, 3.0, 4.0]);
    let mut neg_zero = base.clone();
    (m.next_overrides, m.next_origins) = (base_ov, base_orig);
    (m.next_origins[span_i][1], m.next_origins[host_i][1], m.next_origins[body_i][1]) = (0.0_f32, 0.0_f32, -0.0_f32);
    let bl = m.curr_geom(&taffy).local(&neg_zero, body_i);
    crate::runtime::types::set_local_override(&mut m.next_overrides, &mut neg_zero[body_i], MRect::new(bl.x, bl.y, bl.w, 0.0_f32));
    neg_zero[span_child_i].set_deferred_offscreen(true);
    m.next_origins[span_child_i] = [0.0; 2];
    m.place_span_y(&taffy, &mut neg_zero, span_i);
    let nzt = m.curr_geom(&taffy).target(&neg_zero, span_child_i);
    *m.layout = taffy;
    assert_eq!((nzt[1].to_bits(), nzt[3].to_bits()), ((-0.0_f32).to_bits(), (-0.0_f32).to_bits()));
}

#[test]
fn span_y_of_re_resolves_affected_nested_and_detached_overlays() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let fixed = el().key("fixed").absolute(380.0, 30.0).size(60.0, 20.0);
        let early_det = col()
            .key("early-det")
            .size(50.0, 60.0)
            .child(el().key("early-det-child").absolute(2.0, 3.0).size(10.0, 8.0))
            .anchored("trig", Side::Bottom, Align::Start, 4.0);
        let nested_trig = col()
            .key("nested-trig")
            .size(50.0, 60.0)
            .child(el().key("nested-trig-child").absolute(4.0, 5.0).size(10.0, 8.0))
            .anchored("trig", Side::Bottom, Align::Start, 4.0);
        let nested_bound = col()
            .key("nested-bound")
            .size(30.0, 30.0)
            .child(el().key("nested-bound-child").absolute(1.0, 2.0).size(8.0, 6.0))
            .anchored_rect([100.0, 515.0, 40.0, 20.0], Side::Top, Align::Start, 4.0)
            .anchored_in("span-bound");
        let indep = col()
            .key("indep")
            .size(40.0, 20.0)
            .child(el().key("indep-child").absolute(3.0, 4.0).size(10.0, 8.0))
            .anchored("fixed", Side::Bottom, Align::Start, 4.0);
        let cyc_a = col()
            .key("cyc-a")
            .size(30.0, 20.0)
            .anchored("cyc-b", Side::Bottom, Align::Start, 4.0)
            .anchored_in("span");
        let cyc_b = col()
            .key("cyc-b")
            .size(30.0, 20.0)
            .anchored("cyc-a", Side::Bottom, Align::Start, 4.0);
        let span = col()
            .key("span")
            .absolute(10.0, 20.0)
            .size(200.0, 120.0)
            .span_y_of("body")
            .child(el().key("trig").absolute(10.0, 10.0).size(40.0, 20.0))
            .child(el().key("span-bound").absolute(0.0, 0.0).size(200.0, 560.0))
            .child(nested_trig)
            .child(nested_bound)
            .child(indep)
            .child(cyc_a)
            .child(cyc_b);
        let late_det = col()
            .key("late-det")
            .size(30.0, 20.0)
            .anchored("nested-trig-child", Side::Right, Align::Start, 4.0);
        let indep_follower = col()
            .key("indep-follower")
            .size(24.0, 16.0)
            .anchored("indep-child", Side::Right, Align::Start, 4.0);
        let span_det = col()
            .key("span-det")
            .size(30.0, 30.0)
            .anchored("span", Side::Bottom, Align::Start, 4.0);
        let body = el().key("body").absolute(500.0, 490.0).size(80.0, 40.0);
        let host = col()
            .key("host")
            .absolute(20.0, 10.0)
            .size(760.0, 580.0)
            .child(fixed)
            .child(early_det)
            .child(span)
            .child(late_det)
            .child(indep_follower)
            .child(span_det)
            .child(body);
        col().size(800.0, 600.0).child(host)
    }

    let mut rt = Runtime::new((), view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let base = rt.core().tree.nodes.clone();
    let idx = |k| node_idx(&base, k);
    let (span_i, body_i) = (idx("span"), idx("body"));
    let (nested_trig_i, nested_trig_child_i) = (idx("nested-trig"), idx("nested-trig-child"));
    let (nested_bound_i, nested_bound_child_i) = (idx("nested-bound"), idx("nested-bound-child"));
    let (early_det_i, early_det_child_i) = (idx("early-det"), idx("early-det-child"));
    let (late_det_i, span_det_i) = (idx("late-det"), idx("span-det"));
    let (indep_i, indep_child_i, indep_follower_i) =
        (idx("indep"), idx("indep-child"), idx("indep-follower"));
    let (cyc_a_i, cyc_b_i) = (idx("cyc-a"), idx("cyc-b"));

    // 1. After deferred placement, `span_y_of` shifts `span` to y=500..540. Nested trigger and
    //    boundary overlays flip, detached (early and transitive late) overlays re-target, and
    //    independent overlays plus cycles bounded by `span` stay untouched/suppressed.
    assert_eq!(rt.node_target(nested_trig_i), [40.0, 446.0, 90.0, 506.0]);
    assert_eq!(rt.node_local(nested_trig_i), MRect::new(10.0, -54.0, 50.0, 60.0));
    assert_eq!(rt.node_target(nested_trig_child_i), [44.0, 451.0, 54.0, 459.0]);
    assert_eq!(resolved_anchor_of(&base[nested_trig_i]), Some((Side::Top, Align::Start)));
    assert_eq!(rt.node_target(nested_bound_i), [100.0, 539.0, 130.0, 569.0]);
    assert_eq!(rt.node_local(nested_bound_i), MRect::new(70.0, 39.0, 30.0, 30.0));
    assert_eq!(rt.node_target(nested_bound_child_i), [101.0, 541.0, 109.0, 547.0]);
    assert_eq!(resolved_anchor_of(&base[nested_bound_i]), Some((Side::Bottom, Align::Start)));
    assert_eq!(rt.node_target(early_det_i), [40.0, 446.0, 90.0, 506.0]);
    assert_eq!(rt.node_local(early_det_i), MRect::new(20.0, 436.0, 50.0, 60.0));
    assert_eq!(rt.node_target(early_det_child_i), [42.0, 449.0, 52.0, 457.0]);
    assert_eq!(resolved_anchor_of(&base[early_det_i]), Some((Side::Top, Align::Start)));
    assert_eq!(rt.node_target(late_det_i), [58.0, 451.0, 88.0, 471.0]);
    assert_eq!(rt.node_local(late_det_i), MRect::new(38.0, 441.0, 30.0, 20.0));
    assert_eq!(rt.node_target(span_det_i), [30.0, 544.0, 60.0, 574.0]);
    assert_eq!(rt.node_target(indep_i), [400.0, 64.0, 440.0, 84.0]);
    assert_eq!(rt.node_local(indep_i), MRect::new(370.0, -436.0, 40.0, 20.0));
    assert_eq!(rt.node_target(indep_child_i), [403.0, 68.0, 413.0, 76.0]);
    assert_eq!(rt.node_target(indep_follower_i), [417.0, 68.0, 441.0, 84.0]);
    assert_eq!((rt.node_target(cyc_a_i), resolved_anchor_of(&base[cyc_a_i])), ([0.0; 4], None));
    assert_eq!((rt.node_target(cyc_b_i), resolved_anchor_of(&base[cyc_b_i])), ([0.0; 4], None));
    let (base_ov, base_orig) = (rt.core().tree.local_overrides.clone(), rt.core().tree.root_origins.clone());
    let (core, app) = rt.split_mut();
    let (mut m, _text) = core.measurement(&app, false);
    let taffy = std::mem::replace(m.layout, crate::runtime::LayoutEngine::with_capacity(0));
    let sentinel = [11.0, 22.0, 33.0, 44.0];
    // 2. Height-only `span_y_of` update re-resolves overlays anchored to `span`.
    let mut tall = base.clone();
    (m.next_overrides, m.next_origins) = (base_ov.clone(), base_orig.clone());
    let bl = m.curr_geom(&taffy).local(&tall, body_i);
    crate::runtime::types::set_local_override(&mut m.next_overrides, &mut tall[body_i], MRect::new(bl.x, bl.y, bl.w, 570.0 - base_orig[body_i][1]));
    set_target_rect(&mut tall, &taffy, &mut m.next_overrides, &mut m.next_origins, indep_follower_i, sentinel);
    m.place_span_y(&taffy, &mut tall, span_i);
    let g = m.curr_geom(&taffy);
    assert_eq!((g.target(&tall, span_det_i), g.local(&tall, span_det_i)), ([30.0, 466.0, 60.0, 496.0], MRect::new(10.0, 456.0, 30.0, 30.0)));
    assert_eq!((resolved_anchor_of(&tall[span_det_i]), g.target(&tall, indep_follower_i)), (Some((Side::Top, Align::Start)), sentinel));
    // 3. Shifting `span` back up flips nested/detached overlays back and resyncs `indep.local`.
    let mut up = base.clone();
    (m.next_overrides, m.next_origins) = (base_ov, base_orig);
    set_target_rect(&mut up, &taffy, &mut m.next_overrides, &mut m.next_origins, body_i, [520.0, 100.0, 600.0, 140.0]);
    set_target_rect(&mut up, &taffy, &mut m.next_overrides, &mut m.next_origins, indep_follower_i, sentinel);
    m.place_span_y(&taffy, &mut up, span_i);
    let g = m.curr_geom(&taffy);
    assert_eq!(g.target(&up, nested_trig_i), [40.0, 134.0, 90.0, 194.0]);
    assert_eq!(g.local(&up, nested_trig_i), MRect::new(10.0, 34.0, 50.0, 60.0));
    assert_eq!(resolved_anchor_of(&up[nested_trig_i]), Some((Side::Bottom, Align::Start)));
    assert_eq!((g.target(&up, nested_bound_i), g.target(&up, nested_bound_child_i)), ([100.0, 481.0, 130.0, 511.0], [101.0, 483.0, 109.0, 489.0]));
    assert_eq!(resolved_anchor_of(&up[nested_bound_i]), Some((Side::Top, Align::Start)));
    assert_eq!((g.target(&up, early_det_i), g.target(&up, late_det_i), g.target(&up, span_det_i)), ([40.0, 134.0, 90.0, 194.0], [58.0, 139.0, 88.0, 159.0], [30.0, 144.0, 60.0, 174.0]));
    assert_eq!((g.target(&up, indep_i), g.local(&up, indep_i)), ([400.0, 64.0, 440.0, 84.0], MRect::new(370.0, -36.0, 40.0, 20.0)));
    assert_eq!(g.target(&up, indep_follower_i), sentinel);
    assert_eq!((g.target(&up, cyc_a_i), resolved_anchor_of(&up[cyc_a_i])), ([0.0; 4], None));
    assert_eq!((g.target(&up, cyc_b_i), resolved_anchor_of(&up[cyc_b_i])), ([0.0; 4], None));
    *m.layout = taffy;
}
