//! Regression tests verifying that isolated `RetainedRegion` splices coalesce contiguous runs of
//! plain, in-flow, keyed leaf siblings into a single `ReusedSpan` while preserving the 256-sibling
//! bounds-check threshold, barrier boundaries, unsupported parents, and bit-exact parity.

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::{
    Color, Cx, Direction, El, Env, GrowthSpec, RetainedFallbackReason, RetainedRegion, Runtime, Tx,
    col, el, row, text,
};
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;

const DT: f64 = 1.0 / 120.0;

fn assert_instances_bit_identical(
    a: &[crate::render::Instance],
    b: &[crate::render::Instance],
    label: &str,
) {
    assert_eq!(a.len(), b.len(), "{label}: instance count mismatch");
    for (idx, (ia, ib)) in a.iter().zip(b).enumerate() {
        assert_eq!(
            ia.rect.map(f32::to_bits),
            ib.rect.map(f32::to_bits),
            "{label}[{idx}].rect"
        );
        assert_eq!(
            ia.radii.map(f32::to_bits),
            ib.radii.map(f32::to_bits),
            "{label}[{idx}].radii"
        );
        assert_eq!(
            ia.fill.map(f32::to_bits),
            ib.fill.map(f32::to_bits),
            "{label}[{idx}].fill"
        );
        assert_eq!(
            ia.border.map(f32::to_bits),
            ib.border.map(f32::to_bits),
            "{label}[{idx}].border"
        );
        assert_eq!(
            ia.params.map(f32::to_bits),
            ib.params.map(f32::to_bits),
            "{label}[{idx}].params"
        );
        assert_eq!(
            ia.uv.map(f32::to_bits),
            ib.uv.map(f32::to_bits),
            "{label}[{idx}].uv"
        );
        assert_eq!(
            ia.clip.map(f32::to_bits),
            ib.clip.map(f32::to_bits),
            "{label}[{idx}].clip"
        );
        assert_eq!(ia.fade, ib.fade, "{label}[{idx}].fade");
        assert_eq!(ia.kind(), ib.kind(), "{label}[{idx}].kind");
    }
}

fn assert_tree_parity<S: 'static>(
    rt_iso: &Runtime<S>,
    rt_full: &Runtime<S>,
    check_a11y: bool,
    label: &str,
) {
    assert_instances_bit_identical(rt_iso.instances(), rt_full.instances(), label);
    if check_a11y {
        assert_eq!(
            rt_iso.a11y_json(),
            rt_full.a11y_json(),
            "{label}: a11y_json mismatch"
        );
    }
    let (a, b) = (rt_iso.core(), rt_full.core());
    assert_eq!(
        a.tree.nodes.len(),
        b.tree.nodes.len(),
        "{label}: node count mismatch"
    );
    for (i, (na, nb)) in a.tree.nodes.iter().zip(&b.tree.nodes).enumerate() {
        assert_eq!(na.path.as_str(), nb.path.as_str(), "{label}: path at {i}");
        assert_eq!(na.key.as_deref(), nb.key.as_deref(), "{label}: key at {i}");
        assert_eq!(na.parent(), nb.parent(), "{label}: parent at {i}");
        assert_eq!(
            { let l = a.node_local(i); [l.x.to_bits(), l.y.to_bits(), l.w.to_bits(), l.h.to_bits()] },
            { let l = b.node_local(i); [l.x.to_bits(), l.y.to_bits(), l.w.to_bits(), l.h.to_bits()] },
            "{label}: local rect mismatch at {i} ({:?})",
            na.path.as_str(),
        );
        assert_eq!(
            na.target.map(f32::to_bits),
            nb.target.map(f32::to_bits),
            "{label}: target rect mismatch at {i} ({:?})",
            na.path.as_str(),
        );
        assert_eq!(
            a.node_inset(na).map(f32::to_bits),
            b.node_inset(nb).map(f32::to_bits),
            "{label}: inset mismatch at {i} ({:?})",
            na.path.as_str(),
        );
    }
}

#[test]
fn retained_splice_coalesces_ten_thousand_keyed_siblings_to_constant_spans() {
    struct State {
        handle: RetainedRegion,
        white: bool,
        count: usize,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let lamp = s
            .handle
            .view("host", |s: &State, _| {
                el().size(32.0, 32.0).key("lamp").fill(if s.white {
                    Color::WHITE
                } else {
                    Color::BLACK
                })
            })
            .size(32.0, 32.0);
        let others = (0..s.count).map(|i| el().size(1.0, 1.0).key(format!("box-{i}")));
        col().w_full().h_full().child(lamp).children(others)
    }

    for count in [16usize, 10_000] {
        let make = || {
            let views = Arc::new(AtomicUsize::new(0));
            let mut rt = Runtime::new(
                State {
                    handle: RetainedRegion::new(),
                    white: false,
                    count,
                    root_views: Arc::clone(&views),
                },
                view,
                (600.0, 500.0),
                Env::new(true, 1.25),
            );
            rt.set_paint_keep_strict(true);
            rt.frame(0.0);
            (rt, views)
        };
        let (mut rt_iso, views_iso) = make();
        let (mut rt_full, _) = make();

        for step in 1u64..=2 {
            rt_iso.update_retained(|s, tx| {
                s.white = !s.white;
                tx.instant();
                assert!(s.handle.invalidate());
            });
            rt_full.update(|s, tx| {
                s.white = !s.white;
                tx.instant();
            });
            rt_iso.frame(DT);
            rt_full.frame(DT);

            assert_eq!(
                views_iso.load(Ordering::Relaxed),
                1,
                "count={count} step={step}"
            );
            assert_eq!(rt_iso.stats.commits, step + 1, "count={count} step={step}");
            assert_eq!(
                rt_iso.retained_stats().splices,
                step,
                "count={count} step={step}"
            );
            assert_eq!(
                rt_iso.retained_stats().fallbacks,
                0,
                "count={count} step={step}"
            );
            // Same-size in-place retained splice emits `[0..start)` and `[end..old_len)`.
            assert_eq!(
                rt_iso.core().commit.memo_reuse.last_reused_spans,
                2,
                "count={count} step={step}: expected 2 reused spans (O(1)), not O(count)"
            );
            assert_eq!(
                rt_iso.core().commit.memo_reuse.last_reused_nodes,
                count + 2,
                "count={count} step={step}: all untouched nodes must remain reused"
            );
            assert_eq!(
                rt_iso.core().paint.keep.or_init().check_mismatches,
                0,
                "count={count} step={step}: paint keep strict mismatch"
            );
            assert_tree_parity(
                &rt_iso,
                &rt_full,
                count <= 16,
                &format!("count={count} step={step}"),
            );
        }
    }
}

#[test]
fn retained_splice_coalesces_around_middle_region_and_shifted_indices() {
    struct State {
        handle: RetainedRegion,
        expanded: bool,
        before: usize,
        after: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let lamp = s
            .handle
            .view("host", |s: &State, _| {
                if s.expanded {
                    col()
                        .key("lamp-wrap")
                        .size(32.0, 32.0)
                        .child(el().key("lamp-a").size(16.0, 16.0).fill(Color::WHITE))
                        .child(el().key("lamp-b").size(16.0, 16.0).fill(Color::BLACK))
                } else {
                    el().key("lamp-single").size(32.0, 32.0).fill(Color::BLACK)
                }
            })
            .size(32.0, 32.0);
        col()
            .w_full()
            .h_full()
            .children((0..s.before).map(|i| el().size(1.0, 1.0).key(format!("pre-{i}"))))
            .child(lamp)
            .children((0..s.after).map(|i| el().size(1.0, 1.0).key(format!("post-{i}"))))
    }

    let make = || {
        let mut rt = Runtime::new(
            State {
                handle: RetainedRegion::new(),
                expanded: false,
                before: 200,
                after: 300,
            },
            view,
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        rt
    };
    let mut rt_iso = make();
    let mut rt_full = make();

    for (step, expanded) in [(1u64, true), (2, false)] {
        rt_iso.update_retained(|s, tx| {
            s.expanded = expanded;
            tx.instant();
            assert!(s.handle.invalidate());
        });
        rt_full.update(|s, tx| {
            s.expanded = expanded;
            tx.instant();
        });
        rt_iso.frame(DT);
        rt_full.frame(DT);

        assert_eq!(rt_iso.retained_stats().splices, step);
        assert_eq!(rt_iso.retained_stats().fallbacks, 0);
        // Root (1) + pre run (1) + host (1) + post run (1).
        assert_eq!(rt_iso.core().commit.memo_reuse.last_reused_spans, 4);
        assert_eq!(rt_iso.core().commit.memo_reuse.last_reused_nodes, 502);
        assert_eq!(rt_iso.core().paint.keep.or_init().check_mismatches, 0);
        assert_tree_parity(&rt_iso, &rt_full, true, &format!("expanded={expanded}"));
    }
}

#[test]
fn retained_splice_preserves_256_sibling_bounds_threshold() {
    struct State {
        handle: RetainedRegion,
        white: bool,
        grow: bool,
        definite: bool,
        count: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let host = s.handle.view("host", |s: &State, _| {
            el().key("lamp")
                .size(
                    if s.white { 48.0 } else { 32.0 },
                    if s.grow { 48.0 } else { 32.0 },
                )
                .fill(if s.white { Color::WHITE } else { Color::BLACK })
        });
        let host = if s.definite {
            host.size(100.0, 32.0)
        } else {
            host.w(100.0)
        };
        let others = (0..s.count).map(|i| el().size(1.0, 1.0).key(format!("box-{i}")));
        col().w_full().h_full().child(host).children(others)
    }

    for (count, definite, grow, expect_splice) in [
        (255, false, false, true),
        (256, false, false, true),
        (256, false, true, false),
        (257, false, false, false),
        (257, true, false, true),
    ] {
        let mut rt = Runtime::new(
            State {
                handle: RetainedRegion::new(),
                white: false,
                grow: false,
                definite,
                count,
            },
            view,
            (400.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        rt.update_retained(|s, tx| {
            s.white = true;
            s.grow = grow;
            tx.instant();
            assert!(s.handle.invalidate());
        });
        rt.frame(DT);

        let label = format!("count={count} definite={definite} grow={grow}");
        if expect_splice {
            assert_eq!(rt.retained_stats().splices, 1, "{label}: expected splice");
            assert_eq!(
                rt.retained_stats().fallbacks,
                0,
                "{label}: unexpected fallback"
            );
            // Definite hosts use the same-size in-place path (2 spans); auto-height hosts under
            // `w_full().h_full()` roots splice out-of-place (3 spans).
            let expected_spans = if definite { 2 } else { 3 };
            assert_eq!(
                rt.core().commit.memo_reuse.last_reused_spans,
                expected_spans,
                "{label}: expected {expected_spans} coalesced spans"
            );
            assert_eq!(
                rt.core().commit.memo_reuse.last_reused_nodes,
                count + 2,
                "{label}"
            );
        } else {
            assert_eq!(rt.retained_stats().splices, 0, "{label}: expected fallback");
            assert_eq!(
                rt.retained_stats().fallbacks,
                1,
                "{label}: expected 1 fallback"
            );
            assert_eq!(
                rt.retained_stats().last_fallback,
                Some(RetainedFallbackReason::LayoutBoundsChanged),
                "{label}: expected LayoutBoundsChanged"
            );
        }
    }
}

#[test]
fn retained_splice_coalescing_stops_at_barriers_and_unsupported_parents() {
    #[derive(Clone, Copy)]
    enum Barrier {
        Unkeyed,
        Handler,
        GrowthLeaf,
        Nested,
        Absolute,
        Text,
        ColdVisual,
    }

    struct State {
        handle: RetainedRegion,
        white: bool,
        barrier: Barrier,
        clicks: usize,
        renamed: bool,
    }

    fn barrier_view(s: &State, _: &mut Cx<State>) -> El {
        let lamp = s
            .handle
            .view("host", |s: &State, _| {
                if s.white {
                    // Change interior node count (1 -> 2) to stay on the out-of-place path and
                    // exercise barrier splitting across coalesced sibling runs.
                    col()
                        .key("lamp")
                        .size(32.0, 32.0)
                        .fill(Color::WHITE)
                        .child(el().key("lamp-dot").size(4.0, 4.0))
                } else {
                    el().key("lamp").size(32.0, 32.0).fill(Color::BLACK)
                }
            })
            .size(32.0, 32.0);
        let mid = match s.barrier {
            Barrier::Unkeyed => el().size(1.0, 1.0),
            Barrier::Handler => {
                el().key("btn")
                    .size(1.0, 1.0)
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.clicks += 1;
                    })
            }
            Barrier::GrowthLeaf => el()
                .key("grow")
                .size(1.0, 1.0)
                .growth(GrowthSpec::default()),
            Barrier::Nested => col()
                .key("nest")
                .size(2.0, 2.0)
                .child(el().key("inner").size(1.0, 1.0)),
            Barrier::Absolute => el().key("abs").size(1.0, 1.0).absolute(0.0, 0.0),
            Barrier::Text => text("hello").key("txt"),
            Barrier::ColdVisual => el().key("vis").size(1.0, 1.0).hover_fill(Color::WHITE),
        };
        let suffix_key = if s.renamed { "b-renamed" } else { "b-0" };
        col()
            .w_full()
            .h_full()
            .child(lamp)
            .children((0..4).map(|i| el().size(1.0, 1.0).key(format!("a-{i}"))))
            .child(mid)
            .child(el().size(1.0, 1.0).key(suffix_key))
            .children((1..4).map(|i| el().size(1.0, 1.0).key(format!("b-{i}"))))
    }

    for (label, barrier, extra_nodes) in [
        ("unkeyed", Barrier::Unkeyed, 1usize),
        ("handler", Barrier::Handler, 1),
        ("growth-leaf", Barrier::GrowthLeaf, 1),
        ("nested", Barrier::Nested, 2),
        ("absolute", Barrier::Absolute, 1),
        ("text", Barrier::Text, 1),
        ("cold-visual", Barrier::ColdVisual, 1),
    ] {
        let make = || {
            let mut rt = Runtime::new(
                State {
                    handle: RetainedRegion::new(),
                    white: false,
                    barrier,
                    clicks: 0,
                    renamed: false,
                },
                barrier_view,
                (400.0, 400.0),
                Env::new(true, 1.0),
            );
            rt.set_paint_keep_strict(true);
            rt.frame(0.0);
            rt
        };
        let mut rt_iso = make();
        let mut rt_full = make();

        // Rename one keyed sibling on a full rebuild, then run an isolated splice.
        rt_iso.update(|s, tx| {
            s.renamed = true;
            tx.instant();
        });
        rt_full.update(|s, tx| {
            s.renamed = true;
            tx.instant();
        });
        rt_iso.frame(DT);
        rt_full.frame(DT);

        rt_iso.update_retained(|s, tx| {
            s.white = true;
            tx.instant();
            assert!(s.handle.invalidate());
        });
        rt_full.update(|s, tx| {
            s.white = true;
            tx.instant();
        });
        rt_iso.frame(DT);
        rt_full.frame(DT);

        assert_eq!(rt_iso.retained_stats().splices, 1, "{label}");
        assert_eq!(rt_iso.retained_stats().fallbacks, 0, "{label}");
        // Root (1) + host (1) + prefix run (1) + barrier (1) + suffix run (1).
        assert_eq!(
            rt_iso.core().commit.memo_reuse.last_reused_spans,
            5,
            "{label}: barrier must split the coalesced sibling span"
        );
        assert_eq!(
            rt_iso.core().commit.memo_reuse.last_reused_nodes,
            10 + extra_nodes,
            "{label}"
        );
        assert_eq!(rt_iso.state.clicks, 0, "{label}");
        assert_eq!(
            rt_iso.core().paint.keep.or_init().check_mismatches,
            0,
            "{label}"
        );
        assert_tree_parity(&rt_iso, &rt_full, true, label);
    }

    // Unsupported parents: growth stack and RTL column must keep siblings uncoalesced.
    #[derive(Clone, Copy)]
    enum ParentMode {
        Growth,
        Rtl,
    }
    struct ParentState {
        handle: RetainedRegion,
        white: bool,
        mode: ParentMode,
    }
    fn parent_view(s: &ParentState, _: &mut Cx<ParentState>) -> El {
        let lamp = s
            .handle
            .view("host", |s: &ParentState, _| {
                if s.white {
                    // Change interior node count (1 -> 2) to stay on the out-of-place path for RTL.
                    col()
                        .key("lamp")
                        .size(32.0, 32.0)
                        .fill(Color::WHITE)
                        .child(el().key("lamp-dot").size(4.0, 4.0))
                } else {
                    el().key("lamp").size(32.0, 32.0).fill(Color::BLACK)
                }
            })
            .size(32.0, 32.0);
        let others = (0..10).map(|i| el().size(1.0, 1.0).key(format!("box-{i}")));
        match s.mode {
            ParentMode::Growth => col()
                .w_full()
                .h_full()
                .growth(GrowthSpec::default())
                .child(row().key("row-host").size(32.0, 32.0).child(lamp))
                .children(others),
            ParentMode::Rtl => col()
                .w_full()
                .h_full()
                .dir(Direction::Rtl)
                .child(lamp)
                .children(others),
        }
    }
    for (label, mode, expected_spans) in [
        ("growth-parent", ParentMode::Growth, 13usize),
        ("rtl-parent", ParentMode::Rtl, 12),
    ] {
        let mut rt = Runtime::new(
            ParentState {
                handle: RetainedRegion::new(),
                white: false,
                mode,
            },
            parent_view,
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update_retained(|s, tx| {
            s.white = true;
            tx.instant();
            assert!(s.handle.invalidate());
        });
        rt.frame(DT);
        assert_eq!(rt.retained_stats().splices, 1, "{label}");
        assert_eq!(rt.retained_stats().fallbacks, 0, "{label}");
        assert_eq!(
            rt.core().commit.memo_reuse.last_reused_spans,
            expected_spans,
            "{label}: unsupported parent must not coalesce keyed siblings"
        );
    }

    // Dirty spine ancestor between two runs splits coalescing cleanly.
    struct DualState {
        a: RetainedRegion,
        b: RetainedRegion,
        white: bool,
    }
    fn dual_view(s: &DualState, _: &mut Cx<DualState>) -> El {
        let lamp_a =
            s.a.view("host-a", |s: &DualState, _| {
                el().key("lamp-a").size(32.0, 32.0).fill(if s.white {
                    Color::WHITE
                } else {
                    Color::BLACK
                })
            })
            .size(32.0, 32.0);
        let lamp_b =
            s.b.view("host-b", |s: &DualState, _| {
                el().key("lamp-b").size(32.0, 32.0).fill(if s.white {
                    Color::BLACK
                } else {
                    Color::WHITE
                })
            })
            .size(32.0, 32.0);
        col()
            .w_full()
            .h_full()
            .child(lamp_a)
            .children((0..4).map(|i| el().size(1.0, 1.0).key(format!("a-{i}"))))
            .child(row().key("mid-spine").size(32.0, 32.0).child(lamp_b))
            .children((0..4).map(|i| el().size(1.0, 1.0).key(format!("b-{i}"))))
    }
    let make_dual = || {
        let mut rt = Runtime::new(
            DualState {
                a: RetainedRegion::new(),
                b: RetainedRegion::new(),
                white: false,
            },
            dual_view,
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        rt
    };
    let mut rt_iso = make_dual();
    let mut rt_full = make_dual();
    rt_iso.update_retained(|s, tx| {
        s.white = true;
        tx.instant();
        assert!(s.a.invalidate());
        assert!(s.b.invalidate());
    });
    rt_full.update(|s, tx| {
        s.white = true;
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(rt_iso.retained_stats().splices, 1);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    // Root (1) + host-a (1) + a run (1) + mid-spine (1) + host-b (1) + b run (1).
    assert_eq!(rt_iso.core().commit.memo_reuse.last_reused_spans, 6);
    assert_eq!(rt_iso.core().commit.memo_reuse.last_reused_nodes, 12);
    assert_eq!(rt_iso.core().paint.keep.or_init().check_mismatches, 0);
    assert_tree_parity(&rt_iso, &rt_full, true, "dual-spine-barrier");
}

#[test]
fn retained_splice_coalesces_after_sibling_key_change_without_barrier() {
    struct State {
        handle: RetainedRegion,
        white: bool,
        renamed: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let lamp = s
            .handle
            .view("host", |s: &State, _| {
                el().key("lamp").size(32.0, 32.0).fill(if s.white {
                    Color::WHITE
                } else {
                    Color::BLACK
                })
            })
            .size(32.0, 32.0);
        let mid_key = if s.renamed { "box-mid-alt" } else { "box-mid" };
        col()
            .w_full()
            .h_full()
            .child(lamp)
            .children((0..4).map(|i| el().size(1.0, 1.0).key(format!("box-a-{i}"))))
            .child(el().size(1.0, 1.0).key(mid_key))
            .children((0..4).map(|i| el().size(1.0, 1.0).key(format!("box-b-{i}"))))
    }
    let make = || {
        let mut rt = Runtime::new(
            State {
                handle: RetainedRegion::new(),
                white: false,
                renamed: false,
            },
            view,
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        rt
    };
    let mut rt_iso = make();
    let mut rt_full = make();
    rt_iso.update(|s, tx| {
        s.renamed = true;
        tx.instant();
    });
    rt_full.update(|s, tx| {
        s.renamed = true;
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);

    rt_iso.update_retained(|s, tx| {
        s.white = true;
        tx.instant();
        assert!(s.handle.invalidate());
    });
    rt_full.update(|s, tx| {
        s.white = true;
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);

    assert_eq!(rt_iso.retained_stats().splices, 1);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    // Same-size in-place retained splice emits `[0..start)` and `[end..old_len)`.
    assert_eq!(rt_iso.core().commit.memo_reuse.last_reused_spans, 2);
    assert_eq!(rt_iso.core().commit.memo_reuse.last_reused_nodes, 11);
    assert_eq!(rt_iso.core().paint.keep.or_init().check_mismatches, 0);
    assert_tree_parity(&rt_iso, &rt_full, true, "renamed-keyed-sibling");
}
