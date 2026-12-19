use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::{
    Color, Cx, El, Env, RetainedFallbackReason, RetainedRegion, Runtime, TextEdit, TextStyle, col,
    el, row, text, text_input,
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
        assert_eq!(
            [
                a.local.x.to_bits(),
                a.local.y.to_bits(),
                a.local.w.to_bits(),
                a.local.h.to_bits()
            ],
            [
                b.local.x.to_bits(),
                b.local.y.to_bits(),
                b.local.w.to_bits(),
                b.local.h.to_bits()
            ],
            "{label}: local mismatch at {i} ({:?}): {:?} vs {:?}",
            a.path.as_str(),
            a.local,
            b.local,
        );
        assert_eq!(
            a.target.map(f32::to_bits),
            b.target.map(f32::to_bits),
            "{label}: target mismatch at {i} ({:?}): {:?} vs {:?}",
            a.path.as_str(),
            a.target,
            b.target,
        );
        assert_eq!(
            rt_iso.core().tree.tables.node_inset(a).map(f32::to_bits),
            rt_ref.core().tree.tables.node_inset(b).map(f32::to_bits),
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
