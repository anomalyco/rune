use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::runtime::paint::PaintSlotExt as _;
use crate::{
    Color, Cx, El, Env, RetainedFallbackReason, RetainedRegion, Runtime, ScrollSpec, TextEdit,
    TextStyle, VirtualItems, col, el, memo, row, text, text_input,
};

const DT: f64 = 1.0 / 60.0;

fn assert_node_index_exact<S: 'static>(rt: &Runtime<S>, label: &str) {
    let nodes = &rt.core().tree.nodes;
    let index = &rt.core().tree.node_index;
    assert_eq!(index.len(), nodes.len(), "{label}: node_index len mismatch");
    for (i, n) in nodes.iter().enumerate() {
        assert_eq!(
            index.get(&n.id).copied(),
            Some(i),
            "{label}: node_index mismatch at node {i} ({:?})",
            n.path.as_str(),
        );
    }
}

fn assert_same_tree<S: 'static>(rt_iso: &Runtime<S>, rt_ref: &Runtime<S>, label: &str) {
    assert_node_index_exact(rt_iso, label);
    let iso_nodes = &rt_iso.core().tree.nodes;
    let ref_nodes = &rt_ref.core().tree.nodes;
    assert_eq!(
        iso_nodes.len(),
        ref_nodes.len(),
        "{label}: node count mismatch"
    );
    for (i, (a, b)) in iso_nodes.iter().zip(ref_nodes.iter()).enumerate() {
        assert_eq!(
            a.path.as_str(),
            b.path.as_str(),
            "{label}: path mismatch at {i}"
        );
        assert_eq!(a.parent(), b.parent(), "{label}: parent mismatch at {i}");
        let (la, lb) = (rt_iso.node_local(i), rt_ref.node_local(i));
        assert_eq!(
            [la.x.to_bits(), la.y.to_bits(), la.w.to_bits(), la.h.to_bits()],
            [lb.x.to_bits(), lb.y.to_bits(), lb.w.to_bits(), lb.h.to_bits()],
            "{label}: local mismatch at {i} ({:?}): {:?} vs {:?}",
            a.path.as_str(),
            la,
            lb,
        );
        let (ta, tb) = (rt_iso.node_target(i), rt_ref.node_target(i));
        assert_eq!(
            ta.map(f32::to_bits),
            tb.map(f32::to_bits),
            "{label}: target mismatch at {i} ({:?}): {:?} vs {:?}",
            a.path.as_str(),
            ta,
            tb,
        );
        assert_eq!(
            rt_iso.core().node_inset(a).map(f32::to_bits),
            rt_ref.core().node_inset(b).map(f32::to_bits),
            "{label}: inset mismatch at {i} ({:?})",
            a.path.as_str(),
        );
        assert_eq!(
            a.text_layout().is_some(),
            b.text_layout().is_some(),
            "{label}: text_layout presence mismatch at {i} ({:?})",
            a.path.as_str(),
        );
    }
    let iso_els = rt_iso.elements();
    let ref_els = rt_ref.elements();
    assert_eq!(
        iso_els.len(),
        ref_els.len(),
        "{label}: element count mismatch"
    );
    for (i, (a, b)) in iso_els.iter().zip(ref_els.iter()).enumerate() {
        assert_eq!(a.path, b.path, "{label}: element path mismatch at {i}");
        assert_eq!(a.key, b.key, "{label}: element key mismatch at {i}");
        assert_eq!(a.text, b.text, "{label}: element text mismatch at {i}");
        assert_eq!(
            a.rect.map(f32::to_bits),
            b.rect.map(f32::to_bits),
            "{label}: element rect mismatch at {i}"
        );
        assert_eq!(
            a.target.map(f32::to_bits),
            b.target.map(f32::to_bits),
            "{label}: element target mismatch at {i}"
        );
    }
}

#[test]
fn same_size_retained_update_uses_in_place_fast_path_with_full_parity() {
    struct State {
        count: u32,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let badge =
            s.region
                .view("status", |s: &State, _| {
                    row()
                        .key("body")
                        .w_full()
                        .h_full()
                        .gap(6.0)
                        .child(el().key("dot").size(10.0, 10.0).fill(
                            if s.count.is_multiple_of(2) {
                                Color::WHITE
                            } else {
                                Color::BLACK
                            },
                        ))
                        .child(
                            text(format!("Count {}", s.count))
                                .key("lbl")
                                .font(TextStyle::new(13.0, 400.0))
                                .color(Color::WHITE),
                        )
                })
                .size(320.0, 44.0)
                .padding(6.0)
                .border(1.0, Color::WHITE);

        let mut list = col().size(400.0, 800.0).child(badge);
        for i in 0..600 {
            list = list.child(
                row().key(format!("row-{i}")).size(320.0, 12.0).child(
                    el().key(format!("cell-{i}"))
                        .size(12.0, 10.0)
                        .fill(Color::WHITE),
                ),
            );
        }
        list
    }

    let make = |count: u32| {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State {
                count,
                region: RetainedRegion::new(),
                root_views: Arc::clone(&views),
            },
            view,
            (400.0, 800.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make(0);
    let ptr_before = rt_iso.core().tree.nodes.as_ptr();
    let spare_cap_before = rt_iso.core().tree.spare_nodes.capacity();
    assert!(rt_iso.core().tree.nodes.len() > 1200);

    for step in 1..=3u32 {
        rt_iso.stats.layout_nodes = 0;
        rt_iso.update_retained(|s, tx| {
            s.count = step;
            tx.instant();
            s.region.invalidate();
        });
        rt_iso.frame(DT);

        assert_eq!(
            views_iso.load(Ordering::Relaxed),
            1,
            "step {step}: root view must not re-run"
        );
        assert_eq!(
            rt_iso.core().tree.nodes.as_ptr(),
            ptr_before,
            "step {step}: nodes buffer moved"
        );
        assert_eq!(
            rt_iso.core().tree.spare_nodes.capacity(),
            spare_cap_before,
            "step {step}: spare_nodes must stay untouched",
        );
        assert!(rt_iso.core().tree.spare_nodes.is_empty());
        assert_eq!(
            rt_iso.core().commit.memo_reuse.in_place_retained_splices,
            u64::from(step)
        );
        assert_eq!(rt_iso.core().commit.memo_reuse.last_skip_spans_len, 2);
        assert_eq!(rt_iso.retained_stats().splices, u64::from(step));
        assert_eq!(rt_iso.retained_stats().fallbacks, 0);
        assert!(
            rt_iso.stats.layout_nodes > 0 && rt_iso.stats.layout_nodes <= 16,
            "step {step}: expected subtree-bounded layout_nodes, got {}",
            rt_iso.stats.layout_nodes,
        );
    }

    let (rt_fresh, _) = make(3);
    assert_same_tree(&rt_iso, &rt_fresh, "same-size in-place vs fresh");
}

#[test]
fn retained_size_change_falls_back_cleanly_then_resumes_in_place() {
    struct State {
        extra: bool,
        tick: u32,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let panel = s
            .region
            .view("panel", |s: &State, _| {
                let mut r = row().key("body").w_full().h_full().gap(4.0).child(
                    text(format!("T{}", s.tick))
                        .key("lbl")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(Color::WHITE),
                );
                if s.extra {
                    r = r.child(el().key("extra").size(14.0, 14.0).fill(Color::WHITE));
                }
                r
            })
            .size(280.0, 36.0);
        let mut root = col().size(400.0, 400.0).child(panel);
        for i in 0..80 {
            root = root.child(el().key(format!("s-{i}")).size(100.0, 2.0));
        }
        root
    }

    let make = |extra: bool, tick: u32| {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State {
                extra,
                tick,
                region: RetainedRegion::new(),
                root_views: Arc::clone(&views),
            },
            view,
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make(false, 0);

    // +1 node skips in-place without triggering a root rebuild or fallback.
    rt_iso.update_retained(|s, tx| {
        s.extra = true;
        s.tick = 1;
        tx.instant();
        s.region.invalidate();
    });
    rt_iso.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), 1);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_retained_splices, 0);
    let (rt_grow, _) = make(true, 1);
    assert_same_tree(&rt_iso, &rt_grow, "grow +1");

    // -1 node also skips in-place cleanly with zero fallback.
    rt_iso.update_retained(|s, tx| {
        s.extra = false;
        s.tick = 2;
        tx.instant();
        s.region.invalidate();
    });
    rt_iso.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), 1);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_retained_splices, 0);
    let (rt_shrink, _) = make(false, 2);
    assert_same_tree(&rt_iso, &rt_shrink, "shrink -1");

    // Next same-size update resumes the in-place fast path.
    let ptr_before = rt_iso.core().tree.nodes.as_ptr();
    rt_iso.update_retained(|s, tx| {
        s.tick = 3;
        tx.instant();
        s.region.invalidate();
    });
    rt_iso.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), 1);
    assert_eq!(rt_iso.core().tree.nodes.as_ptr(), ptr_before);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_retained_splices, 1);
    let (rt_after, _) = make(false, 3);
    assert_same_tree(&rt_iso, &rt_after, "resumed same-size");
}

#[test]
fn retained_typing_hits_in_place_and_auto_height_wrap_rolls_back_cleanly() {
    struct State {
        edit: TextEdit,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let composer_host = s
            .region
            .view("composer-host", |s: &State, _| {
                col().key("composer-inner").w_full().child(
                    text_input(&s.edit, TextStyle::new(14.0, 400.0))
                        .key("composer")
                        .w_full()
                        .on_edit(|a: &mut State| &mut a.edit),
                )
            })
            .w_full()
            .padding(8.0);
        let mut root = col().key("root").size(600.0, 600.0).child(composer_host);
        for i in 0..120 {
            root = root.child(el().key(format!("msg-{i}")).w_full().h(4.0));
        }
        root
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State {
                edit: TextEdit::new("hel"),
                region: RetainedRegion::new(),
                root_views: Arc::clone(&views),
            },
            view,
            (600.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.click("composer");
        rt.frame(DT);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();
    let base_views = views_iso.load(Ordering::Relaxed);
    let ptr_before = rt_iso.core().tree.nodes.as_ptr();

    // Same-line typing keeps height unchanged and hits the in-place fast path.
    rt_iso.update_retained(|s, tx| {
        s.edit.insert("lo");
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.edit.insert("lo");
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), base_views);
    assert_eq!(rt_iso.core().tree.nodes.as_ptr(), ptr_before);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_retained_splices, 1);
    assert_eq!(rt_iso.core().commit.memo_reuse.last_skip_spans_len, 2);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    assert_same_tree(&rt_iso, &rt_full, "typing same line");

    // Newline wrap grows the auto-height host -> rolls back cleanly to LayoutBoundsChanged rebuild.
    rt_iso.update_retained(|s, tx| {
        s.edit.insert("\nline 2");
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.edit.insert("\nline 2");
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), base_views + 1);
    assert_eq!(
        rt_iso.retained_stats().last_fallback,
        Some(RetainedFallbackReason::LayoutBoundsChanged),
    );
    assert_same_tree(&rt_iso, &rt_full, "typing wrap fallback");
}

#[test]
fn in_place_retained_supports_interior_and_exterior_memos_and_scroll_overflow() {
    struct State {
        edit: TextEdit,
        tb_ver: u32,
        tb_extra: bool,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.focus_into_popovers();
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let composer_host = s
            .region
            .view("composer-host", |s: &State, _| {
                let tb_ver = s.tb_ver;
                let tb_extra = s.tb_extra;
                let toolbar = memo("toolbar", (tb_ver, tb_extra), move || {
                    let mut r = row()
                        .key("tb-row")
                        .w_full()
                        .h(20.0)
                        .gap(4.0)
                        .child(
                            text(format!("tb-{tb_ver}"))
                                .key("tb-lbl")
                                .font(TextStyle::new(12.0, 400.0))
                                .color(Color::WHITE),
                        )
                        .child(el().key("tb-dot").size(12.0, 12.0).fill(Color::WHITE));
                    if tb_extra {
                        r = r.child(el().key("tb-extra").size(8.0, 8.0).fill(Color::BLACK));
                    }
                    r
                });
                col()
                    .key("composer-inner")
                    .w_full()
                    .gap(4.0)
                    .child(
                        text_input(&s.edit, TextStyle::new(14.0, 400.0))
                            .key("composer")
                            .w_full()
                            .on_edit(|a: &mut State| &mut a.edit),
                    )
                    .child(toolbar)
            })
            .w_full()
            .padding(8.0);

        let mut scroller = col()
            .key("ext-scroll")
            .size(300.0, 100.0)
            .scroll(ScrollSpec::default());
        for i in 0..4 {
            scroller = scroller.child(el().key(format!("sc-{i}")).size(280.0, 30.0));
        }
        let mut root = col()
            .key("root")
            .size(600.0, 800.0)
            .child(composer_host)
            .child(scroller);
        for i in 0..80 {
            root = root.child(memo(format!("ext-m-{i}"), 0u32, move || {
                row()
                    .size(200.0, 6.0)
                    .child(el().key(format!("em-{i}")).size(6.0, 6.0).fill(Color::WHITE))
            }));
        }
        root
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State {
                edit: TextEdit::new("hi"),
                tb_ver: 0,
                tb_extra: false,
                region: RetainedRegion::new(),
                root_views: Arc::clone(&views),
            },
            view,
            (600.0, 800.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.click("composer");
        rt.frame(DT);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();
    let base_views = views_iso.load(Ordering::Relaxed);
    let ptr_before = rt_iso.core().tree.nodes.as_ptr();
    let spare_cap_before = rt_iso.core().tree.spare_nodes.capacity();
    let ext_memo_count = rt_iso.core().commit.memo_reuse.flattened.len();
    assert!(ext_memo_count >= 80);

    // 1. Keystroke with unchanged interior memo hits in-place and warms the memo index.
    rt_iso.update_retained(|s, tx| {
        s.edit.insert("a");
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.edit.insert("a");
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), base_views);
    assert_eq!(rt_iso.core().tree.nodes.as_ptr(), ptr_before);
    assert_eq!(rt_iso.core().tree.spare_nodes.capacity(), spare_cap_before);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_retained_splices, 1);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_memo_index_hits, 0);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_scroll_overflow_skips, 1);
    assert!(rt_iso.core().commit.memo_reuse.last_reused_spans >= 3);
    assert!(rt_iso.core().tree.topo_is_synced());
    assert_eq!(rt_iso.paint_keep_mismatches(), 0);
    assert_same_tree(&rt_iso, &rt_full, "memo keystroke 1");

    // 2. Second keystroke reuses the cached interior memo index without scanning exterior memos.
    rt_iso.update_retained(|s, tx| {
        s.edit.insert("b");
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.edit.insert("b");
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), base_views);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_retained_splices, 2);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_memo_index_hits, 1);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_scroll_overflow_skips, 2);
    assert_eq!(rt_iso.core().commit.memo_reuse.flattened.len(), ext_memo_count);
    assert!(rt_iso.core().tree.topo_is_synced());
    assert_eq!(rt_iso.paint_keep_mismatches(), 0);
    assert_same_tree(&rt_iso, &rt_full, "memo keystroke 2");

    // 3. Same-size interior memo rebuild replaces the interior cache entry in place.
    rt_iso.update_retained(|s, tx| {
        s.edit.insert("c");
        s.tb_ver = 1;
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.edit.insert("c");
        s.tb_ver = 1;
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), base_views);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_retained_splices, 3);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_memo_index_hits, 2);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_scroll_overflow_skips, 3);
    assert_eq!(rt_iso.core().commit.memo_reuse.flattened.len(), ext_memo_count);
    assert!(rt_iso.core().tree.topo_is_synced());
    assert_eq!(rt_iso.paint_keep_mismatches(), 0);
    assert_same_tree(&rt_iso, &rt_full, "memo same-size miss");

    // 4. Bumping `live_layout_gen` invalidates `scroll_overflow_gen` while keeping memo index warm.
    rt_iso.update_retained(|s, tx| {
        s.edit.insert("d");
        tx.instant();
        s.region.invalidate();
    });
    let next_live_gen = rt_iso.core().frame.live_layout_gen.wrapping_add(1);
    rt_iso.core_mut().frame.live_layout_gen = next_live_gen;
    rt_full.update(|s, tx| {
        s.edit.insert("d");
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_retained_splices, 4);
    assert!(rt_iso.core().commit.memo_reuse.in_place_memo_index_hits >= 2);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_scroll_overflow_skips, 3);
    assert_same_tree(&rt_iso, &rt_full, "memo re-hit after live_layout_gen bump");

    // 5. Structural growth inside the interior memo skips in-place without root fallback.
    rt_iso.update_retained(|s, tx| {
        s.tb_extra = true;
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.tb_extra = true;
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), base_views);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_retained_splices, 4);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_scroll_overflow_skips, 3);
    assert!(rt_iso.core().tree.topo_is_synced());
    assert_same_tree(&rt_iso, &rt_full, "memo structural grow skip");

    // 6. Follow-up same-size keystroke resumes both in-place and exterior scroll-overflow skipping.
    rt_iso.update_retained(|s, tx| {
        s.edit.insert("e");
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.edit.insert("e");
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_retained_splices, 5);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_scroll_overflow_skips, 4);
    assert!(rt_iso.core().tree.topo_is_synced());
    assert_same_tree(&rt_iso, &rt_full, "memo resume in-place");
}

#[test]
fn in_place_retained_allows_unrelated_exterior_overlay_and_virtual_items_and_blocks_coupled() {
    struct StaticItems;
    impl VirtualItems for StaticItems {
        fn version(&self) -> u64 {
            1
        }
        fn keys(&self) -> Vec<String> {
            vec!["i0".into(), "i1".into(), "i2".into()]
        }
        fn build(&self, key: &str) -> El {
            el().size(40.0, 12.0)
                .fill(Color::WHITE)
                .child(text(key.to_owned()).color(Color::BLACK))
        }
    }

    struct State {
        tick: u32,
        anchor_inner: bool,
        items: Rc<StaticItems>,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let anchor = if s.anchor_inner { "inner-target" } else { "hdr" };
        let panel = s
            .region
            .view("panel", |s: &State, _| {
                row().key("body").w_full().h_full().child(
                    text(format!("v{}", s.tick))
                        .key("inner-target")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(Color::WHITE),
                )
            })
            .size(200.0, 32.0);
        let mut root = col()
            .key("root")
            .size(400.0, 400.0)
            .child(el().key("hdr").size(120.0, 20.0).fill(Color::WHITE))
            .child(text("settled reveal").key("rev").reveal(0.2).color(Color::WHITE))
            .child(
                col()
                    .key("ext-items")
                    .size(160.0, 48.0)
                    .virtual_items(Rc::clone(&s.items) as Rc<dyn VirtualItems>),
            )
            .child(panel)
            .child(
                el().key("tip")
                    .size(80.0, 18.0)
                    .fill(Color::BLACK)
                    .above(anchor, 4.0),
            );
        for i in 0..40 {
            root = root.child(el().key(format!("s-{i}")).size(100.0, 2.0));
        }
        root
    }

    let make = |anchor_inner: bool| {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State {
                tick: 0,
                anchor_inner,
                items: Rc::new(StaticItems),
                region: RetainedRegion::new(),
                root_views: Arc::clone(&views),
            },
            view,
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make(false);
    let (mut rt_full, _) = make(false);
    rt_iso.core_mut().commit.virtual_culled.insert("#0/stale".into());
    rt_iso.update_retained(|s, tx| {
        s.tick = 1;
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.tick = 1;
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), 1);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    assert_eq!(rt_iso.core().commit.memo_reuse.in_place_retained_splices, 1);
    assert!(rt_iso.core().commit.virtual_culled.is_empty());
    assert!(rt_iso.core().tree.topo_is_synced());
    assert_eq!(rt_iso.paint_keep_mismatches(), 0);
    assert_same_tree(&rt_iso, &rt_full, "unrelated exterior overlay/virtual_items/reveal");

    // Overlay anchored to a key inside the retained region must skip in-place cleanly.
    let (mut rt_coupled, views_coupled) = make(true);
    let (mut rt_coupled_full, _) = make(true);
    rt_coupled.update_retained(|s, tx| {
        s.tick = 1;
        tx.instant();
        s.region.invalidate();
    });
    rt_coupled_full.update(|s, tx| {
        s.tick = 1;
        tx.instant();
    });
    rt_coupled.frame(DT);
    rt_coupled_full.frame(DT);
    assert_eq!(views_coupled.load(Ordering::Relaxed), 1);
    assert_eq!(rt_coupled.core().commit.memo_reuse.in_place_retained_splices, 0);
    assert!(rt_coupled.core().tree.topo_is_synced());
    assert_same_tree(&rt_coupled, &rt_coupled_full, "coupled exterior overlay skips in-place");
}

#[test]
fn in_place_retained_excludes_ancestor_virtual_items_and_ancestor_scrollport() {
    struct AncVirtualState {
        tick: u32,
        items: Rc<ItemWithRegion>,
        region: Arc<RetainedRegion>,
    }
    struct ItemWithRegion {
        region: Arc<RetainedRegion>,
    }
    impl VirtualItems for ItemWithRegion {
        fn version(&self) -> u64 {
            1
        }
        fn keys(&self) -> Vec<String> {
            vec!["k0".into()]
        }
        fn build(&self, _key: &str) -> El {
            col().size(180.0, 28.0).child(
                self.region
                    .view("nested", |s: &AncVirtualState, _| {
                        row().key("body").w_full().h_full().child(
                            text(format!("v{}", s.tick))
                                .key("lbl")
                                .font(TextStyle::new(12.0, 400.0))
                                .color(Color::WHITE),
                        )
                    })
                    .size(160.0, 24.0),
            )
        }
    }
    fn anc_virtual_view(s: &AncVirtualState, _: &mut Cx<AncVirtualState>) -> El {
        col().key("root").size(300.0, 200.0).child(
            col()
                .key("vitems")
                .size(200.0, 60.0)
                .virtual_items(Rc::clone(&s.items) as Rc<dyn VirtualItems>),
        )
    }
    let make_anc_v = || {
        let region = Arc::new(RetainedRegion::new());
        let items = Rc::new(ItemWithRegion {
            region: Arc::clone(&region),
        });
        let mut rt = Runtime::new(
            AncVirtualState {
                tick: 0,
                items,
                region,
            },
            anc_virtual_view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };
    let mut rt_v = make_anc_v();
    let mut rt_v_full = make_anc_v();
    rt_v.update_retained(|s, tx| {
        s.tick = 1;
        tx.instant();
        s.region.invalidate();
    });
    rt_v_full.update(|s, tx| {
        s.tick = 1;
        tx.instant();
    });
    rt_v.frame(DT);
    rt_v_full.frame(DT);
    assert_eq!(rt_v.core().commit.memo_reuse.in_place_retained_splices, 0);
    assert!(rt_v.core().tree.topo_is_synced());
    assert_same_tree(&rt_v, &rt_v_full, "ancestor virtual_items rejected");

    // Ancestor scrollport containing the spliced region must still recompute its overflow;
    // only the strictly exterior sibling scrollport is skipped.
    struct AncScrollState {
        tick: u32,
        region: RetainedRegion,
    }
    fn anc_scroll_view(s: &AncScrollState, _: &mut Cx<AncScrollState>) -> El {
        let panel = s
            .region
            .view("panel", |s: &AncScrollState, _| {
                row().key("body").w_full().h_full().child(
                    text(format!("s{}", s.tick))
                        .key("lbl")
                        .font(TextStyle::new(12.0, 400.0))
                        .color(Color::WHITE),
                )
            })
            .size(200.0, 32.0);
        let mut anc = col()
            .key("anc-scroll")
            .size(300.0, 100.0)
            .scroll(ScrollSpec::default())
            .child(panel);
        for i in 0..3 {
            anc = anc.child(el().key(format!("a-{i}")).size(260.0, 40.0));
        }
        let mut sib = col()
            .key("sib-scroll")
            .size(300.0, 100.0)
            .scroll(ScrollSpec::default());
        for i in 0..4 {
            sib = sib.child(el().key(format!("b-{i}")).size(260.0, 30.0));
        }
        col().key("root").size(400.0, 400.0).child(anc).child(sib)
    }
    let make_anc_s = || {
        let mut rt = Runtime::new(
            AncScrollState {
                tick: 0,
                region: RetainedRegion::new(),
            },
            anc_scroll_view,
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };
    let mut rt_s = make_anc_s();
    let mut rt_s_full = make_anc_s();
    for step in 1..=2u32 {
        rt_s.update_retained(|s, tx| {
            s.tick = step;
            tx.instant();
            s.region.invalidate();
        });
        rt_s_full.update(|s, tx| {
            s.tick = step;
            tx.instant();
        });
        rt_s.frame(DT);
        rt_s_full.frame(DT);
        assert_eq!(rt_s.core().commit.memo_reuse.in_place_retained_splices, u64::from(step));
        assert_eq!(rt_s.core().commit.memo_reuse.in_place_scroll_overflow_skips, u64::from(step));
        assert!(rt_s.core().tree.topo_is_synced());
        assert_eq!(rt_s.paint_keep_mismatches(), 0);
        assert_same_tree(&rt_s, &rt_s_full, "ancestor scrollport not skipped");
    }
}

#[test]
fn in_place_retained_detects_empty_boundary_and_span_y_of_keys() {
    #[derive(Clone, Copy)]
    enum DepKind {
        Boundary,
        SpanY,
    }
    struct State {
        tick: u32,
        inner_empty: bool,
        dep: DepKind,
        region: RetainedRegion,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let panel = s
            .region
            .view("panel", |s: &State, _| {
                let inner_key = if s.inner_empty { "" } else { "inner" };
                row().key("body").w_full().h_full().child(
                    text(format!("k{}", s.tick))
                        .key(inner_key)
                        .font(TextStyle::new(12.0, 400.0))
                        .color(Color::WHITE),
                )
            })
            .size(180.0, 28.0);
        let dep_el = match s.dep {
            DepKind::Boundary => el()
                .key("tip")
                .size(60.0, 16.0)
                .above("hdr", 4.0)
                .anchored_in(""),
            DepKind::SpanY => el()
                .key("bar")
                .absolute(0.0, 0.0)
                .size(4.0, 0.0)
                .span_y_of(""),
        };
        col()
            .key("root")
            .size(360.0, 240.0)
            .child(el().key("hdr").size(100.0, 18.0))
            .child(panel)
            .child(dep_el)
    }
    for (dep, dep_name) in [(DepKind::Boundary, "boundary"), (DepKind::SpanY, "span_y_of")] {
        for inner_empty in [true, false] {
            let make = || {
                let mut rt = Runtime::new(
                    State {
                        tick: 0,
                        inner_empty,
                        dep,
                        region: RetainedRegion::new(),
                    },
                    view,
                    (360.0, 240.0),
                    Env::new(true, 1.0),
                );
                rt.frame(0.0);
                rt
            };
            let mut rt_iso = make();
            let mut rt_full = make();
            rt_iso.update_retained(|s, tx| {
                s.tick = 1;
                tx.instant();
                s.region.invalidate();
            });
            rt_full.update(|s, tx| {
                s.tick = 1;
                tx.instant();
            });
            rt_iso.frame(DT);
            rt_full.frame(DT);
            let want = u64::from(!inner_empty);
            assert_eq!(
                rt_iso.core().commit.memo_reuse.in_place_retained_splices,
                want,
                "{dep_name} inner_empty={inner_empty}",
            );
            assert!(rt_iso.core().tree.topo_is_synced());
            assert_eq!(rt_iso.paint_keep_mismatches(), 0);
            assert_same_tree(&rt_iso, &rt_full, &format!("{dep_name} inner_empty={inner_empty}"));
        }
    }
}

fn node_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn assert_instances_bit_identical(
    a: &[crate::render::Instance],
    b: &[crate::render::Instance],
    label: &str,
) {
    assert_eq!(a.len(), b.len(), "{label}: instance count mismatch");
    for (idx, (ia, ib)) in a.iter().zip(b).enumerate() {
        assert_eq!(ia.rect.map(f32::to_bits), ib.rect.map(f32::to_bits), "{label}[{idx}].rect");
        assert_eq!(ia.radii.map(f32::to_bits), ib.radii.map(f32::to_bits), "{label}[{idx}].radii");
        assert_eq!(ia.fill.map(f32::to_bits), ib.fill.map(f32::to_bits), "{label}[{idx}].fill");
        assert_eq!(ia.border.map(f32::to_bits), ib.border.map(f32::to_bits), "{label}[{idx}].border");
        assert_eq!(ia.params.map(f32::to_bits), ib.params.map(f32::to_bits), "{label}[{idx}].params");
        if ia.kind() == Some(crate::render::Kind::Glyph) && ia.radii[3] == 0.0 {
            assert_eq!(
                [ia.uv[2], ia.uv[3]].map(f32::to_bits),
                [ib.uv[2], ib.uv[3]].map(f32::to_bits),
                "{label}[{idx}].uv[2..4]",
            );
        } else {
            assert_eq!(ia.uv.map(f32::to_bits), ib.uv.map(f32::to_bits), "{label}[{idx}].uv");
        }
        assert_eq!(ia.clip.map(f32::to_bits), ib.clip.map(f32::to_bits), "{label}[{idx}].clip");
        assert_eq!(ia.fade, ib.fade, "{label}[{idx}].fade");
    }
}

#[test]
fn in_place_retained_splice_enables_fast_clean_own_with_parity() {
    struct State {
        edit: TextEdit,
        ext_edit: TextEdit,
        region: RetainedRegion,
        has_suffix: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let host = s
            .region
            .view("composer-host", |s: &State, _| {
                col().key("composer-inner").w_full().child(
                    text_input(&s.edit, TextStyle::new(14.0, 400.0))
                        .key("composer")
                        .w_full()
                        .on_edit(|a: &mut State| &mut a.edit),
                )
            })
            .w_full()
            .padding(8.0);
        let mut root = col()
            .key("root")
            .size(480.0, 400.0)
            .child(el().key("pre-box").size(40.0, 12.0).fill(Color::WHITE))
            .child(
                text_input(&s.ext_edit, TextStyle::new(14.0, 400.0))
                    .key("ext-input")
                    .w_full()
                    .on_edit(|a: &mut State| &mut a.ext_edit),
            )
            .child(host);
        if s.has_suffix {
            root = root.child(el().key("post-box").size(40.0, 12.0).fill(Color::BLACK));
        }
        root
    }

    for has_suffix in [true, false] {
        let make = |force_copy: bool| {
            let mut rt = Runtime::new(
                State {
                    edit: TextEdit::new("hi"),
                    ext_edit: TextEdit::new("search"),
                    region: RetainedRegion::new(),
                    has_suffix,
                },
                view,
                (480.0, 400.0),
                Env::new(true, 1.0),
            );
            rt.set_paint_keep_strict(true);
            if force_copy {
                rt.set_paint_keep_copies(true);
            }
            rt.frame(0.0);
            rt.click("composer");
            rt.frame(DT);
            rt
        };
        let (mut rt_verify, mut rt_copy, mut rt_full) = (make(false), make(true), make(false));
        let start = node_idx(&rt_verify, "composer-host") + 1;
        let total = rt_verify.core().tree.nodes.len();
        let post_box_idx = has_suffix.then(|| node_idx(&rt_verify, "post-box"));
        let end = post_box_idx.unwrap_or(total);
        let pre_box_idx = node_idx(&rt_verify, "pre-box");
        let ext_input_idx = node_idx(&rt_verify, "ext-input");
        let expected_spans: Vec<(u32, u32)> = if end < total {
            vec![(0, start as u32), (end as u32, total as u32)]
        } else {
            vec![(0, start as u32)]
        };
        let ext_epoch_verify = rt_verify.core().tree.nodes[ext_input_idx].epoch;
        let ext_epoch_copy = rt_copy.core().tree.nodes[ext_input_idx].epoch;

        for (step, ch) in [(1u64, "a"), (2u64, "b")] {
            for rt in [&mut rt_verify, &mut rt_copy] {
                rt.update_retained(|s, tx| {
                    s.edit.insert(ch);
                    tx.instant();
                    assert!(s.region.invalidate());
                });
                rt.frame(DT);
            }
            rt_full.update(|s, tx| {
                s.edit.insert(ch);
                tx.instant();
            });
            rt_full.core_mut().paint.keep.or_insert().off_once = true;
            rt_full.frame(DT);

            for (mode, rt, ext_epoch) in [
                ("verify", &rt_verify, ext_epoch_verify),
                ("copy", &rt_copy, ext_epoch_copy),
            ] {
                let label = format!("suffix={has_suffix} step={step} mode={mode}");
                assert_eq!(rt.core().commit.memo_reuse.in_place_retained_splices, step, "{label}");
                assert_eq!(rt.retained_stats().splices, step, "{label}: splices");
                assert_eq!(rt.retained_stats().fallbacks, 0, "{label}: fallbacks");
                assert_eq!(rt.core().tree.nodes[ext_input_idx].epoch, ext_epoch, "{label}: ext-input epoch");
                let k = rt.core().paint.keep.or_init();
                assert!(k.on && k.last_same_topo_fast, "{label}: same_topo_fast");
                assert_eq!(k.same_topo_clean_spans(), expected_spans.as_slice(), "{label}: clean_spans");
                if step >= 2 {
                    assert!(k.last_clean_span_fast, "{label}: clean_span_fast");
                }
                assert!(k.recs[pre_box_idx].keep(), "{label}: pre-box kept");
                assert!(!k.recs[ext_input_idx].keep(), "{label}: ext-input remains unkept");
                if let Some(idx) = post_box_idx {
                    assert!(k.recs[idx].keep(), "{label}: post-box kept");
                }
                assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: mismatches");
                assert_instances_bit_identical(rt.instances(), rt_full.instances(), &label);
            }
        }
    }
}

#[test]
fn full_buffer_retained_splice_cloned_input_span_stays_excluded_from_clean_spans() {
    struct State {
        a: RetainedRegion,
        b: RetainedRegion,
        white: bool,
        ext_edit: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let host_a = s
            .a
            .view("host-a", |s: &State, _| {
                el().key("lamp-a")
                    .size(24.0, 24.0)
                    .fill(if s.white { Color::WHITE } else { Color::BLACK })
            })
            .size(24.0, 24.0);
        let host_b = s
            .b
            .view("host-b", |s: &State, _| {
                el().key("lamp-b")
                    .size(24.0, 24.0)
                    .fill(if s.white { Color::WHITE } else { Color::BLACK })
            })
            .size(24.0, 24.0);
        col()
            .key("root")
            .size(320.0, 240.0)
            .child(
                col()
                    .key("ext-box")
                    .size(200.0, 40.0)
                    .child(el().key("ext-bg").size(16.0, 12.0).fill(Color::WHITE))
                    .child(
                        text_input(&s.ext_edit, TextStyle::new(14.0, 400.0))
                            .key("ext-input")
                            .size(160.0, 24.0)
                            .on_edit(|a: &mut State| &mut a.ext_edit),
                    ),
            )
            .child(host_a)
            .child(host_b)
            .child(el().key("tail").size(16.0, 16.0).fill(Color::WHITE))
    }

    let make = |force_copy: bool| {
        let mut rt = Runtime::new(
            State {
                a: RetainedRegion::new(),
                b: RetainedRegion::new(),
                white: false,
                ext_edit: TextEdit::new("keep"),
            },
            view,
            (320.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        if force_copy {
            rt.set_paint_keep_copies(true);
        }
        rt.frame(0.0);
        rt
    };
    let (mut rt_verify, mut rt_copy, mut rt_full) = (make(false), make(true), make(false));
    let ext_box_idx = node_idx(&rt_verify, "ext-box");
    let ext_bg_idx = node_idx(&rt_verify, "ext-bg");
    let ext_input_idx = node_idx(&rt_verify, "ext-input");

    let mut white = false;
    for step in 1u64..=2 {
        white = !white;
        for rt in [&mut rt_verify, &mut rt_copy] {
            rt.update_retained(|s, tx| {
                s.white = white;
                tx.instant();
                assert!(s.a.invalidate());
                assert!(s.b.invalidate());
            });
            rt.frame(DT);
        }
        rt_full.update(|s, tx| {
            s.white = white;
            tx.instant();
        });
        rt_full.core_mut().paint.keep.or_insert().off_once = true;
        rt_full.frame(DT);

        for (mode, rt) in [("verify", &rt_verify), ("copy", &rt_copy)] {
            let label = format!("step={step} mode={mode}");
            assert_eq!(rt.core().commit.memo_reuse.in_place_retained_splices, 0, "{label}");
            assert_eq!(rt.retained_stats().splices, step, "{label}: splices");
            assert_eq!(rt.retained_stats().fallbacks, 0, "{label}: fallbacks");
            let k = rt.core().paint.keep.or_init();
            assert!(k.on && k.last_same_topo_fast, "{label}: same_topo_fast");
            let spans = k.same_topo_clean_spans();
            for (name, idx) in [("ext-box", ext_box_idx), ("ext-bg", ext_bg_idx), ("ext-input", ext_input_idx)] {
                assert!(
                    !spans.iter().any(|&(s, e)| (s as usize..e as usize).contains(&idx)),
                    "{label}: cloned-input span containing {name} ({idx}) must stay excluded from {spans:?}",
                );
            }
            assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: mismatches");
            assert_instances_bit_identical(rt.instances(), rt_full.instances(), &label);
        }
    }
}
