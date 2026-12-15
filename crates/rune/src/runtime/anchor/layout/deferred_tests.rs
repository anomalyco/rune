use super::{deferred_span_fast_copies, reset_deferred_span_fast_copies};
use crate::runtime::MRect;
use crate::{Cx, El, Env, Runtime, ScrollSpec, col, row, text};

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

    #[cfg(not(feature = "baseline-taffy"))]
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

        #[cfg(not(feature = "baseline-taffy"))]
        assert!(
            deferred_span_fast_copies() > 0,
            "width resize step {step} must execute copy_deferred_span_children fast path"
        );

        for (cn, un) in culled
            .core()
            .tree
            .nodes
            .iter()
            .zip(unculled.core().tree.nodes.iter())
        {
            assert_eq!(cn.path, un.path);
            if cn.deferred_offscreen() {
                assert_eq!(cn.local, MRect::ZERO);
                assert!(
                    cn.text_layout().is_none(),
                    "deferred offscreen leaf {} must not materialize text layout",
                    cn.path
                );
                let p = &culled.core().tree.nodes[cn.parent().unwrap()];
                assert_eq!(cn.target, [p.target[0], p.target[1], p.target[0], p.target[1]]);
            } else {
                assert_eq!(cn.local, un.local, "local mismatch at {}", cn.path);
                assert_eq!(cn.target, un.target, "target mismatch at {}", cn.path);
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
    for (cn, un) in culled
        .core()
        .tree
        .nodes
        .iter()
        .zip(unculled.core().tree.nodes.iter())
    {
        if cn.deferred_offscreen() {
            assert_eq!(cn.local, MRect::ZERO);
            let p = &culled.core().tree.nodes[cn.parent().unwrap()];
            assert_eq!(cn.target, [p.target[0], p.target[1], p.target[0], p.target[1]]);
        } else {
            assert_eq!(cn.local, un.local, "shifted local mismatch at {}", cn.path);
            assert_eq!(cn.target, un.target, "shifted target mismatch at {}", cn.path);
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
        assert_eq!(cn.local, un.local, "materialized local mismatch at {}", cn.path);
        assert_eq!(cn.target, un.target, "materialized target mismatch at {}", cn.path);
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

        for (cn, un) in culled
            .core()
            .tree
            .nodes
            .iter()
            .zip(unculled.core().tree.nodes.iter())
        {
            if cn.deferred_offscreen() {
                assert_eq!(cn.local, MRect::ZERO);
                assert!(cn.text_layout().is_none());
            } else {
                assert_eq!(cn.local, un.local, "relayout step {step} local mismatch at {}", cn.path);
                assert_eq!(cn.target, un.target, "relayout step {step} target mismatch at {}", cn.path);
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
    assert_eq!(culled.core().tree.nodes[r80_c].local.w, 820.0);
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
        assert_eq!(cn.local, un.local);
        assert_eq!(cn.target, un.target);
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
    #[cfg(not(feature = "baseline-taffy"))]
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
    assert_eq!(meta_c.local, meta_u.local);
    assert_eq!(meta_c.target, meta_u.target);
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
    #[cfg(not(feature = "baseline-taffy"))]
    assert!(
        rt.core().tree.nodes[r80 + 1].deferred_offscreen(),
        "r80 children must start deferred offscreen"
    );

    // 1. Width-only Relayout resize: offscreen row r80 updates `local.w` to 820 while deferring
    //    its Scene frame update.
    rt.set_viewport((820.0, 240.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().tree.nodes[r80].local.w, 820.0);

    // 2. Rebuild where `list-memo` reuses the entire list as ONE ancestor ReusedSpan while r80
    //    wakes up via scroll_to_y inside the same commit: `clean_apply_spans` must not skip r80's
    //    waking root, so `Scene` lands exact width 820.0 immediately.
    rt.update(|s, tx| {
        s.tick = 1;
        tx.scroll_to_y("vp", 2400.0);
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
    assert_eq!(rt.core().tree.nodes[r80_now].local.w, 820.0);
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
        rt.state.header_n = 2;
        rt.state.footer_n = 3;
        rt.state.header_reg.invalidate();
        rt.state.footer_reg.invalidate();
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
    for (cn, un) in culled
        .core()
        .tree
        .nodes
        .iter()
        .zip(unculled.core().tree.nodes.iter())
    {
        assert_eq!(cn.path, un.path);
        if cn.deferred_offscreen() {
            assert_eq!(cn.local, MRect::ZERO);
        } else {
            assert_eq!(cn.local, un.local, "local mismatch at {}", cn.path);
            assert_eq!(cn.target, un.target, "target mismatch at {}", cn.path);
        }
    }
}
