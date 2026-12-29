//! End-to-end `PaintKeep` regression tests for `note_commit_delta` same-topology tracking across
//! retained splices (including the split-sibling layout from `#10082`), clearing and recovering
//! across structural splices, and staying sound across text, cold-visual, `backdrop_blur`, and
//! lifted (`.raise()`) siblings.

#![forbid(unsafe_code)]

#[allow(unused_imports)]
use super::super::{SCAN_DYNAMIC_EXCL, SCAN_RANGED};
use crate::runtime::paint::PaintSlotExt as _;
use crate::runtime::paint::state::BitVec;
use crate::{Color, Cx, El, Env, RetainedRegion, Runtime, TextMark, col, el, text};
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
        if ia.kind() == Some(crate::render::Kind::Glyph) && ia.radii[3] == 0.0 {
            assert_eq!(
                [ia.uv[2], ia.uv[3]].map(f32::to_bits),
                [ib.uv[2], ib.uv[3]].map(f32::to_bits),
                "{label}[{idx}].uv[2..4]"
            );
        } else {
            assert_eq!(
                ia.uv.map(f32::to_bits),
                ib.uv.map(f32::to_bits),
                "{label}[{idx}].uv"
            );
        }
        assert_eq!(
            ia.clip.map(f32::to_bits),
            ib.clip.map(f32::to_bits),
            "{label}[{idx}].clip"
        );
        assert_eq!(ia.fade, ib.fade, "{label}[{idx}].fade");
    }
}

fn assert_paint_parity<S: 'static>(
    rt: &Runtime<S>,
    other: &Runtime<S>,
    check_a11y: bool,
    label: &str,
) {
    assert_instances_bit_identical(rt.instances(), other.instances(), label);
    assert_eq!(rt.core().marks, other.core().marks, "{label}: marks");
    assert_eq!(rt.core().hit.hits, other.core().hit.hits, "{label}: hits");
    assert_eq!(
        rt.core().paint.drawn,
        other.core().paint.drawn,
        "{label}: drawn"
    );
    if check_a11y {
        assert_eq!(rt.a11y_json(), other.a11y_json(), "{label}: a11y_json");
    }
}

fn node_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

#[test]
fn retained_splice_paint_accepts_both_clean_intervals_across_adjacent_reuse_spans() {
    struct State {
        handle: RetainedRegion,
        white: bool,
        half: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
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
        let row = |i| el().size(1.0, 0.005).key(format!("box-{i}"));
        let body = col()
            .size(500.0, 400.0)
            .key("body")
            .children((0..s.half).map(row))
            .child(lamp)
            .children((s.half..2 * s.half).map(row));
        col().w_full().h_full().child(body).child(
            col()
                .size(8.0, 8.0)
                .key("tail")
                .child(el().key("footer").size(5.0, 5.0)),
        )
    }

    let env = Env::new(true, 1.25);
    for half in [8usize, 200] {
        let make = |white: bool, force_copy: bool| {
            let mut rt = Runtime::new(
                State {
                    handle: RetainedRegion::new(),
                    white,
                    half,
                },
                view,
                (600.0, 500.0),
                env,
            );
            rt.set_paint_keep_strict(true);
            if force_copy {
                rt.set_paint_keep_copies(true);
            }
            rt.frame(0.0);
            rt
        };
        let mut rt_verify = make(false, false);
        let mut rt_copy = make(false, true);
        let mut rt_full = make(false, false);

        let mut white = false;
        for step in 1u64..=3 {
            white = !white;
            for rt in [&mut rt_verify, &mut rt_copy] {
                rt.update_retained(|s, tx| {
                    s.white = white;
                    tx.instant();
                    assert!(s.handle.invalidate());
                });
                rt.frame(DT);
            }
            rt_full.update(|s, tx| {
                s.white = white;
                tx.instant();
            });
            rt_full.frame(DT);

            for (mode, rt) in [("verify", &rt_verify), ("copy", &rt_copy)] {
                let label = format!("half={half} step={step} mode={mode}");
                assert_eq!(rt.retained_stats().splices, step, "{label}: splices");
                assert_eq!(rt.retained_stats().fallbacks, 0, "{label}: fallbacks");
                let k = rt.core().paint.keep.or_init();
                assert!(k.on, "{label}: paint keep must stay active");
                assert!(k.last_same_topo_fast, "{label}: same_topo_fast");
                assert!(
                    k.same_topo_clean_spans().is_empty(),
                    "{label}: note_commit_delta clears legacy clean_spans in favor of dirty_slots"
                );
                assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: mismatches");
                assert_paint_parity(rt, &rt_full, half <= 8, &label);
            }
        }

        let fresh = make(true, false);
        assert_paint_parity(
            &rt_verify,
            &fresh,
            half <= 8,
            &format!("half={half} fresh-verify"),
        );
        assert_paint_parity(
            &rt_copy,
            &fresh,
            half <= 8,
            &format!("half={half} fresh-copy"),
        );
    }
}

#[test]
fn retained_splice_with_inserted_and_removed_child_clears_and_recovers_clean_spans() {
    struct State {
        handle: RetainedRegion,
        expanded: bool,
        white: bool,
        half: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let host = s
            .handle
            .view("host", |s: &State, _| {
                if s.expanded {
                    col()
                        .key("lamp-wrap")
                        .size(32.0, 32.0)
                        .child(el().key("lamp-a").size(16.0, 16.0).fill(Color::WHITE))
                        .child(el().key("lamp-b").size(16.0, 16.0).fill(Color::BLACK))
                } else {
                    el().key("lamp").size(32.0, 32.0).fill(if s.white {
                        Color::WHITE
                    } else {
                        Color::BLACK
                    })
                }
            })
            .size(32.0, 32.0);
        let body = col()
            .size(500.0, 400.0)
            .key("body")
            .children((0..s.half).map(|i| el().size(1.0, 1.0).key(format!("box-{i}"))))
            .child(host)
            .children((s.half..2 * s.half).map(|i| el().size(1.0, 1.0).key(format!("box-{i}"))));
        col().w_full().h_full().child(body).child(
            col()
                .size(8.0, 8.0)
                .key("tail")
                .child(el().key("footer").size(5.0, 5.0)),
        )
    }

    let half = 12usize;
    let make = |force_copy: bool| {
        let mut rt = Runtime::new(
            State {
                handle: RetainedRegion::new(),
                expanded: false,
                white: false,
                half,
            },
            view,
            (600.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        if force_copy {
            rt.set_paint_keep_copies(true);
        }
        rt.frame(0.0);
        rt
    };
    let mut rt_verify = make(false);
    let mut rt_copy = make(true);
    let mut rt_full = make(false);

    let steps = [
        (1u64, true, false, false, "insert-shift"),
        (2, false, false, false, "remove-shift"),
        (3, false, true, true, "recover-same-topo-1"),
        (4, false, false, true, "recover-same-topo-2"),
    ];
    for (step, expanded, white, expect_same_topo, tag) in steps {
        for rt in [&mut rt_verify, &mut rt_copy] {
            rt.update_retained(|s, tx| {
                s.expanded = expanded;
                s.white = white;
                tx.instant();
                assert!(s.handle.invalidate());
            });
            rt.frame(DT);
        }
        rt_full.update(|s, tx| {
            s.expanded = expanded;
            s.white = white;
            tx.instant();
        });
        rt_full.frame(DT);

        for (mode, rt) in [("verify", &rt_verify), ("copy", &rt_copy)] {
            let label = format!("{tag} mode={mode}");
            assert_eq!(rt.retained_stats().splices, step, "{label}: splices");
            assert_eq!(rt.retained_stats().fallbacks, 0, "{label}: fallbacks");
            let k = rt.core().paint.keep.or_init();
            assert_eq!(
                k.last_same_topo_fast, expect_same_topo,
                "{label}: same_topo_fast"
            );
            assert!(
                k.same_topo_clean_spans().is_empty(),
                "{label}: note_commit_delta clears legacy clean_spans, got {:?}",
                k.same_topo_clean_spans()
            );
            assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: mismatches");
            assert_paint_parity(rt, &rt_full, true, &label);
        }
    }
}

#[test]
fn retained_splice_clean_intervals_handle_text_cold_blur_and_lifted_siblings() {
    #[derive(Clone, Copy)]
    enum Variant {
        TextColdBlur,
        Lifted,
    }

    struct State {
        handle: RetainedRegion,
        white: bool,
        variant: Variant,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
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
        let body = match s.variant {
            Variant::TextColdBlur => col()
                .size(500.0, 400.0)
                .key("body")
                .children((0..4).map(|i| el().size(1.0, 1.0).key(format!("a-{i}"))))
                .child(text("hello").key("txt"))
                .children((0..4).map(|i| el().size(1.0, 1.0).key(format!("b-{i}"))))
                .child(lamp)
                .children((0..4).map(|i| el().size(1.0, 1.0).key(format!("c-{i}"))))
                .child(el().key("cold").size(8.0, 8.0).hover_fill(Color::WHITE))
                .child(el().key("blur").size(8.0, 8.0).backdrop_blur(4.0))
                .children((0..4).map(|i| el().size(1.0, 1.0).key(format!("d-{i}")))),
            Variant::Lifted => col()
                .size(500.0, 400.0)
                .key("body")
                .children((0..4).map(|i| el().size(1.0, 1.0).key(format!("a-{i}"))))
                .child(
                    el().key("lifted")
                        .absolute(10.0, 10.0)
                        .size(12.0, 12.0)
                        .fill(Color::WHITE)
                        .raise(),
                )
                .children((0..4).map(|i| el().size(1.0, 1.0).key(format!("b-{i}"))))
                .child(lamp)
                .children((0..8).map(|i| el().size(1.0, 1.0).key(format!("c-{i}")))),
        };
        col().w_full().h_full().child(body).child(
            col()
                .size(8.0, 8.0)
                .key("tail")
                .child(el().key("footer").size(5.0, 5.0)),
        )
    }

    for (tag, variant, unfit_key) in [
        ("text-cold-blur", Variant::TextColdBlur, "blur"),
        ("lifted", Variant::Lifted, "lifted"),
    ] {
        let make = |force_copy: bool| {
            let mut rt = Runtime::new(
                State {
                    handle: RetainedRegion::new(),
                    white: false,
                    variant,
                },
                view,
                (600.0, 500.0),
                Env::new(true, 1.25),
            );
            rt.set_paint_keep_strict(true);
            if force_copy {
                rt.set_paint_keep_copies(true);
            }
            rt.frame(0.0);
            rt
        };
        let mut rt_verify = make(false);
        let mut rt_copy = make(true);
        let mut rt_full = make(false);
        let unfit_idx = node_idx(&rt_verify, unfit_key);

        let mut white = false;
        for step in 1u64..=3 {
            white = !white;
            for rt in [&mut rt_verify, &mut rt_copy] {
                rt.update_retained(|s, tx| {
                    s.white = white;
                    tx.instant();
                    assert!(s.handle.invalidate());
                });
                rt.frame(DT);
            }
            rt_full.update(|s, tx| {
                s.white = white;
                tx.instant();
            });
            rt_full.frame(DT);

            for (mode, rt) in [("verify", &rt_verify), ("copy", &rt_copy)] {
                let label = format!("{tag} step={step} mode={mode}");
                assert_eq!(rt.retained_stats().splices, step, "{label}: splices");
                assert_eq!(rt.retained_stats().fallbacks, 0, "{label}: fallbacks");
                let k = rt.core().paint.keep.or_init();
                assert!(k.on, "{label}: paint keep active");
                assert!(k.last_same_topo_fast, "{label}: same_topo_fast");
                assert!(
                    k.same_topo_clean_spans().is_empty(),
                    "{label}: note_commit_delta clears legacy clean_spans"
                );
                assert!(
                    !k.recs[unfit_idx].keep(),
                    "{label}: {unfit_key} must stay unfit/unkept inside clean span"
                );
                assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: mismatches");
                assert_paint_parity(rt, &rt_full, true, &label);
            }
        }
    }
}

#[test]
fn bitvec_collect_one_runs_handles_word_boundaries_and_limit() {
    let mut bv = BitVec::new();
    bv.clear_and_resize(130);
    for i in [0, 1, 62, 63, 64, 65, 128, 129] {
        bv.set(i, true);
    }
    let mut runs = vec![(9, 10)];
    assert!(bv.collect_one_runs(130, 4, &mut runs));
    assert_eq!(runs, vec![(0, 2), (62, 66), (128, 130)]);

    assert!(bv.collect_one_runs(129, 3, &mut runs));
    assert_eq!(runs, vec![(0, 2), (62, 66), (128, 129)]);

    assert!(!bv.collect_one_runs(130, 2, &mut runs));
    assert!(runs.is_empty());

    assert!(bv.collect_one_runs(0, 0, &mut runs));
    assert!(runs.is_empty());
}

fn step_non_commit_triple<S: 'static>(
    rt_verify: &mut Runtime<S>,
    rt_copy: &mut Runtime<S>,
    rt_fresh: &mut Runtime<S>,
) {
    rt_verify.core_mut().clear_idle_stamp_for_test();
    rt_copy.core_mut().clear_idle_stamp_for_test();
    rt_fresh.core_mut().clear_idle_stamp_for_test();
    rt_verify.frame(DT);
    rt_copy.frame(DT);
    rt_fresh.core_mut().paint.keep.or_insert().off_once = true;
    rt_fresh.frame(DT);
}

#[test]
fn fast_clean_own_runs_with_text_mark_and_cache_layer() {
    struct State {
        handle: RetainedRegion,
        peer: RetainedRegion,
        white: bool,
        cached: bool,
        mark: Option<String>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        if let Some(path) = &s.mark {
            cx.mark_texts([TextMark::new(path.clone(), 0..4, "mark")]);
        }
        let lamp = s
            .handle
            .view("host", |s: &State, _| {
                el().size(16.0, 16.0).key("lamp").fill(if s.white {
                    Color::WHITE
                } else {
                    Color::BLACK
                })
            })
            .size(16.0, 16.0);
        let peer = s
            .peer
            .view("peer", |_: &State, _| el().size(8.0, 8.0).key("peer-leaf"))
            .size(8.0, 8.0);
        let mut cached = el()
            .key("cached")
            .size(24.0, 24.0)
            .fill(Color::WHITE)
            .child(el().key("cached-leaf").size(8.0, 8.0));
        if s.cached {
            cached = cached.cache();
        }
        col()
            .w_full()
            .h_full()
            .children((0..4).map(|i| el().key(format!("pre-{i}")).size(8.0, 8.0)))
            .child(
                text("mark text")
                    .key("marked")
                    .size(120.0, 18.0)
                    .selectable(true),
            )
            .child(el().key("plain").size(8.0, 8.0).fill(Color::BLACK))
            .child(cached)
            .child(lamp)
            .child(peer)
            .children((0..4).map(|i| el().key(format!("post-{i}")).size(8.0, 8.0)))
    }

    let make = |force_copy: bool| {
        let mut rt = Runtime::new(
            State {
                handle: RetainedRegion::new(),
                peer: RetainedRegion::new(),
                white: false,
                cached: true,
                mark: None,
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
        let path = rt.core().tree.node(node_idx(&rt, "marked")).path.to_string();
        rt.update(|s, tx| {
            s.mark = Some(path);
            tx.instant();
        });
        rt
    };

    let mut rt_verify = make(false);
    let mut rt_copy = make(true);
    let mut rt_fresh = make(false);

    // Frame 1: apply mark and warm `k.end` / cached spans.
    rt_verify.frame(DT);
    rt_copy.frame(DT);
    rt_fresh.core_mut().paint.keep.or_insert().off_once = true;
    rt_fresh.frame(DT);

    // Non-commit frames: the first syncs `prev_paint_epoch` past `rt_fresh`'s Frame 1 commit;
    // the second hits `fast_clean_own` with both mark and `.cache()` active.
    step_non_commit_triple(&mut rt_verify, &mut rt_copy, &mut rt_fresh);
    step_non_commit_triple(&mut rt_verify, &mut rt_copy, &mut rt_fresh);

    for (mode, rt) in [("verify", &rt_verify), ("copy", &rt_copy)] {
        let marked = node_idx(rt, "marked");
        let cached = node_idx(rt, "cached");
        let plain = node_idx(rt, "plain");
        let k = rt.core().paint.keep.or_init();
        assert!(rt.core().tree.has_cache, "{mode}: has_cache");
        assert!(!rt.core().mark_ranges().is_empty(), "{mode}: mark_ranges");
        assert!(k.on && k.last_same_topo_fast && k.last_clean_span_fast, "{mode}: fast_clean_own");
        assert_ne!(k.scan_flags[marked] & SCAN_RANGED, 0, "{mode}: marked SCAN_RANGED");
        assert!(!k.recs[marked].keep(), "{mode}: marked not kept");
        assert!(!k.recs[cached].keep(), "{mode}: cached root not kept");
        assert!(k.recs[plain].keep(), "{mode}: plain sibling kept");
        assert_eq!(rt.paint_keep_mismatches(), 0, "{mode}: mismatches");
        assert_paint_parity(rt, &rt_fresh, false, &format!("non-commit {mode}"));
    }

    // Frame 3: two-region retained splice keeps `last_same_topo_fast` across matching cached spans.
    for rt in [&mut rt_verify, &mut rt_copy] {
        rt.update_retained(|s, tx| {
            s.white = true;
            tx.instant();
            assert!(s.handle.invalidate());
            assert!(s.peer.invalidate());
        });
        rt.frame(DT);
    }
    rt_fresh.update(|s, tx| {
        s.white = true;
        tx.instant();
    });
    rt_fresh.core_mut().paint.keep.or_insert().off_once = true;
    rt_fresh.frame(DT);
    for (mode, rt) in [("verify", &rt_verify), ("copy", &rt_copy)] {
        assert_eq!(rt.retained_stats().splices, 1, "splice {mode}: splices");
        assert_eq!(rt.retained_stats().fallbacks, 0, "splice {mode}: fallbacks");
        let k = rt.core().paint.keep.or_init();
        assert!(k.on && k.last_same_topo_fast, "splice {mode}");
        assert_eq!(rt.paint_keep_mismatches(), 0, "splice {mode}: mismatches");
        assert_paint_parity(rt, &rt_fresh, false, &format!("splice {mode}"));
    }

    // Frame 4: dropping `.cache()` fails closed for one frame so stale `prev.own` never matches.
    for rt in [&mut rt_verify, &mut rt_copy, &mut rt_fresh] {
        rt.update(|s, tx| {
            s.cached = false;
            tx.instant();
        });
    }
    rt_verify.frame(DT);
    rt_copy.frame(DT);
    rt_fresh.core_mut().paint.keep.or_insert().off_once = true;
    rt_fresh.frame(DT);
    for (mode, rt) in [("verify", &rt_verify), ("copy", &rt_copy)] {
        let k = rt.core().paint.keep.or_init();
        assert!(!rt.core().tree.has_cache, "uncached {mode}: has_cache");
        assert!(!k.last_clean_span_fast, "uncached {mode}: transition frame must fail closed");
        assert_eq!(rt.paint_keep_mismatches(), 0, "uncached {mode}: mismatches");
        assert_paint_parity(rt, &rt_fresh, false, &format!("uncached {mode}"));
    }

    // Frame 5: sync `prev_paint_epoch` past `rt_fresh`'s Frame 4 commit, then verify
    // `fast_clean_own` resumes once uncached with the text mark still active.
    step_non_commit_triple(&mut rt_verify, &mut rt_copy, &mut rt_fresh);
    step_non_commit_triple(&mut rt_verify, &mut rt_copy, &mut rt_fresh);
    for (mode, rt) in [("verify", &rt_verify), ("copy", &rt_copy)] {
        let marked = node_idx(rt, "marked");
        let k = rt.core().paint.keep.or_init();
        assert!(k.last_clean_span_fast, "resumed {mode}: fast_clean_own");
        assert_ne!(k.scan_flags[marked] & SCAN_RANGED, 0, "resumed {mode}: SCAN_RANGED");
        assert_eq!(rt.paint_keep_mismatches(), 0, "resumed {mode}: mismatches");
        assert_paint_parity(rt, &rt_fresh, false, &format!("resumed {mode}"));
    }
}

#[test]
fn fast_clean_own_runs_while_sibling_exits() {
    struct State {
        show_toast: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().w_full().h_full().children(
            (0..8).map(|i| el().key(format!("row-{i}")).size(16.0, 8.0).fill(Color::BLACK)),
        );
        if s.show_toast {
            root = root.child(el().key("toast").size(24.0, 24.0).fill(Color::WHITE));
        }
        root
    }

    let make = |force_copy: bool| {
        let mut rt = Runtime::new(
            State { show_toast: true },
            view,
            (200.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.set_paint_keep_strict(true);
        if force_copy {
            rt.set_paint_keep_copies(true);
        }
        rt.frame(0.0);
        rt.frame(DT);
        rt
    };

    let mut rt_verify = make(false);
    let mut rt_copy = make(true);
    let mut rt_fresh = make(false);

    for rt in [&mut rt_verify, &mut rt_copy, &mut rt_fresh] {
        rt.update(|s, _| s.show_toast = false);
    }
    // Frame 1 starts the exit and moves `toast` into exiting slots.
    rt_verify.frame(DT);
    rt_copy.frame(DT);
    rt_fresh.core_mut().paint.keep.or_insert().off_once = true;
    rt_fresh.frame(DT);
    assert!(!rt_verify.core().scene.exiting().is_empty(), "toast should animate its exit");

    // Sync `prev_paint_epoch` past `rt_fresh`'s Frame 1 commit, then step the active exit with
    // identical topology so `fast_clean_own` stays active. Retry a few non-commit frames if a
    // concurrent test bumps the process-wide epoch (matching the growth test below).
    for attempt in 0..8 {
        step_non_commit_triple(&mut rt_verify, &mut rt_copy, &mut rt_fresh);
        if attempt >= 1 && [&rt_verify, &rt_copy].iter().all(|rt| {
            let k = rt.core().paint.keep.or_init();
            k.on && k.last_same_topo_fast && k.last_clean_span_fast
        }) {
            break;
        }
    }

    for (mode, rt) in [("verify", &rt_verify), ("copy", &rt_copy)] {
        let exit_idx = node_idx(rt, "toast");
        let row_idx = node_idx(rt, "row-0");
        let k = rt.core().paint.keep.or_init();
        assert!(!rt.core().scene.exiting().is_empty(), "{mode}: still exiting");
        assert!(
            k.on && k.last_same_topo_fast && k.last_clean_span_fast,
            "{mode}: fast_clean_own (on={} same_topo_fast={} clean_span_fast={} same_topo={} topo_synced={} exiting={})",
            k.on,
            k.last_same_topo_fast,
            k.last_clean_span_fast,
            k.last_same_topo,
            rt.core().tree.topo_is_synced(),
            rt.core().scene.exiting().len(),
        );
        assert_ne!(k.scan_flags[exit_idx] & SCAN_DYNAMIC_EXCL, 0, "{mode}: exiting SCAN_DYNAMIC_EXCL");
        assert!(!k.recs[exit_idx].keep(), "{mode}: exiting node not kept");
        assert_eq!(k.scan_flags[row_idx] & SCAN_DYNAMIC_EXCL, 0, "{mode}: sibling unmarked");
        assert!(k.recs[row_idx].keep(), "{mode}: sibling kept");
        assert_eq!(rt.paint_keep_mismatches(), 0, "{mode}: mismatches");
        assert_paint_parity(rt, &rt_fresh, false, &format!("exiting {mode}"));
    }

    for _ in 0..240 {
        if rt_verify.core().scene.exiting().is_empty() {
            break;
        }
        rt_verify.frame(DT);
        rt_copy.frame(DT);
        rt_fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt_fresh.frame(DT);
    }
    assert!(rt_verify.core().scene.exiting().is_empty(), "toast exit must settle");
    assert_eq!(rt_verify.paint_keep_mismatches(), 0);
    assert_eq!(rt_copy.paint_keep_mismatches(), 0);
}

#[test]
fn fast_clean_own_runs_with_sparse_active_growth_and_matches_fresh() {
    use crate::{GrowthSpec, ScrollSpec};

    struct State {
        heights: Vec<f32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let stack = col().key("stack").w_full().growth(GrowthSpec::default()).children(
            s.heights
                .iter()
                .enumerate()
                .map(|(i, &h)| el().key(format!("row-{i}")).w_full().h(h).fill(Color::WHITE)),
        );
        col()
            .key("vp")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(stack)
    }

    for scale in [1.0_f32, 1.0520834_f32] {
        let make = |force_copy: bool| {
            let mut rt = Runtime::new(
                State { heights: vec![32.0; 10] },
                view,
                (200.0, 480.0),
                Env::new(true, scale),
            );
            rt.set_system_reduced_motion(false);
            rt.set_paint_keep_strict(true);
            if force_copy {
                rt.set_paint_keep_copies(true);
            }
            rt.frame(0.0);
            rt.frame(DT);
            rt.frame(DT);
            rt
        };
        let (mut rt_verify, mut rt_copy, mut rt_fresh) = (make(false), make(true), make(false));

        // 1. Grow the tail row (same topology): settled prefix keeps fast_clean_own active.
        for rt in [&mut rt_verify, &mut rt_copy, &mut rt_fresh] {
            rt.update(|s, tx| { s.heights[9] = 64.0; tx.animated(); });
        }
        rt_verify.frame(DT);
        rt_copy.frame(DT);
        rt_fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt_fresh.frame(DT);
        // Retry a few non-commit frames if a concurrent test bumps the process-wide epoch.
        for attempt in 0..8 {
            step_non_commit_triple(&mut rt_verify, &mut rt_copy, &mut rt_fresh);
            if attempt >= 1 && [&rt_verify, &rt_copy].iter().all(|rt| {
                let k = rt.core().paint.keep.or_init();
                k.on && k.last_same_topo_fast && k.last_clean_span_fast
            }) { break; }
        }

        let row0 = node_idx(&rt_verify, "row-0");
        let row9 = node_idx(&rt_verify, "row-9");
        assert!(rt_verify.core().paint.row_h_at(row9) >= 0.0, "scale={scale}: row-9 animating");
        assert!(rt_verify.core().paint.row_h_at(row0) < 0.0, "scale={scale}: row-0 elided");
        for (mode, rt) in [("verify", &rt_verify), ("copy", &rt_copy)] {
            let paint = &rt.core().paint;
            let k = paint.keep.or_init();
            assert!(k.on && k.last_same_topo_fast && k.last_clean_span_fast, "scale={scale} {mode}: fast_clean_own");
            assert!(!paint.growth_dirty_overflow, "scale={scale} {mode}: unexpected overflow");
            assert!(paint.growth_dirty_nodes.contains(&(row9 as u32)), "scale={scale} {mode}: row-9 dirty");
            assert!(!paint.growth_dirty_nodes.contains(&(row0 as u32)), "scale={scale} {mode}: row-0 clean");
            if paint.row_mask_at(row9) >= 0.0 {
                assert_ne!(k.scan_flags[row9] & SCAN_DYNAMIC_EXCL, 0, "scale={scale} {mode}: masked row excluded");
            }
            assert_eq!(rt.paint_keep_mismatches(), 0, "scale={scale} {mode}: mismatches");
            assert_paint_parity(rt, &rt_fresh, false, &format!("scale={scale} grow {mode}"));
        }

        // 2. Append row-10 while row-9 is still growing (exercises non-empty row_dy_exact).
        for rt in [&mut rt_verify, &mut rt_copy, &mut rt_fresh] {
            rt.update(|s, tx| { s.heights.push(32.0); tx.animated(); });
        }
        rt_verify.frame(DT);
        rt_copy.frame(DT);
        rt_fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt_fresh.frame(DT);
        for attempt in 0..8 {
            step_non_commit_triple(&mut rt_verify, &mut rt_copy, &mut rt_fresh);
            if attempt >= 1 && [&rt_verify, &rt_copy].iter().all(|rt| {
                let k = rt.core().paint.keep.or_init();
                k.on && k.last_same_topo_fast && k.last_clean_span_fast
            }) { break; }
        }

        let row10 = node_idx(&rt_verify, "row-10");
        assert!(!rt_verify.core().paint.row_h.is_empty(), "scale={scale}: row-10 animating");
        for (mode, rt) in [("verify", &rt_verify), ("copy", &rt_copy)] {
            let paint = &rt.core().paint;
            let k = paint.keep.or_init();
            assert!(k.on && k.last_same_topo_fast && k.last_clean_span_fast, "scale={scale} {mode}: append fast_clean_own");
            assert!(paint.growth_dirty_nodes.contains(&(row10 as u32)), "scale={scale} {mode}: row-10 dirty");
            assert_eq!(rt.paint_keep_mismatches(), 0, "scale={scale} {mode}: append mismatches");
            assert_paint_parity(rt, &rt_fresh, false, &format!("scale={scale} append {mode}"));
        }

        // 3. Step until settled, verifying true -> false mask/dirty transitions on every frame.
        for step in 0..240 {
            step_non_commit_triple(&mut rt_verify, &mut rt_copy, &mut rt_fresh);
            for (mode, rt) in [("verify", &rt_verify), ("copy", &rt_copy)] {
                assert_eq!(rt.paint_keep_mismatches(), 0, "scale={scale} {mode} settle#{step}");
                assert_paint_parity(rt, &rt_fresh, false, &format!("scale={scale} settle#{step} {mode}"));
            }
            if !rt_verify.core().motion.growth_active() && rt_verify.core().paint.row_h.is_empty() {
                break;
            }
        }
        assert!(rt_verify.core().paint.row_h.is_empty(), "scale={scale}: growth must settle");
        for _ in 0..8 {
            step_non_commit_triple(&mut rt_verify, &mut rt_copy, &mut rt_fresh);
            if [&rt_verify, &rt_copy].iter().all(|rt| {
                let k = rt.core().paint.keep.or_init();
                k.on && k.last_same_topo_fast && k.last_clean_span_fast
            }) { break; }
        }
        for (mode, rt) in [("verify", &rt_verify), ("copy", &rt_copy)] {
            let k = rt.core().paint.keep.or_init();
            assert!(k.on && k.last_same_topo_fast && k.last_clean_span_fast, "scale={scale} {mode}: post-settle fast_clean_own");
            assert_eq!(rt.paint_keep_mismatches(), 0);
            assert_paint_parity(rt, &rt_fresh, false, &format!("scale={scale} post-settle {mode}"));
        }
    }
}

/// Regression for #11903: freeing a multi-node parked memo subtree via `rest()` or
/// `trim_after_view_close()` clears `tree.topo[slot]` without bumping `nodes_gen` or compacting
/// a dense `TreeState`. Subsequent same-topology frames must refresh `PaintKeep::cur_topo` rather
/// than panicking in `PendingTopo::try_patch`.
#[test]
fn rest_and_trim_after_parking_memo_then_same_topo_commits_stay_in_sync() {
    struct State {
        show_memo: bool,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col()
            .w_full()
            .h_full()
            .child(text(format!("tick {}", s.tick)).key("tick"));
        for i in 0..40 {
            root = root.child(text(format!("live {i}")).key(format!("live-{i}")));
        }
        if s.show_memo {
            root = root.child(crate::memo("parked-sub", 1u32, || {
                col()
                    .child(text("a").key("m-1"))
                    .child(text("b").key("m-2"))
                    .child(text("c").key("m-3"))
                    .child(text("d").key("m-4"))
                    .child(text("e").key("m-5"))
            }));
        }
        // Keep a live trailing slot so the parked memo sits in the interior and `rest()`'s
        // trailing-tombstone trim does not shrink `slot_cap` before the no-compaction check.
        root.child(text("tail").key("tail"))
    }

    for use_rest in [true, false] {
        let mut rt = Runtime::new(
            State { show_memo: true, tick: 0 },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);

        // Unmount the memo so its 6 slots stay parked while live/cap skips compaction.
        rt.update(|s, _| s.show_memo = false);
        rt.frame(DT);
        let gen_before = rt.core().tree.parked_topo_gen();
        let cap_before = rt.core().tree.slot_cap();

        if use_rest {
            rt.rest();
        } else {
            rt.core_mut().trim_after_view_close();
        }
        assert_eq!(rt.core().tree.slot_cap(), cap_before, "expected no compaction (use_rest={use_rest})");
        assert_ne!(rt.core().tree.parked_topo_gen(), gen_before, "expected parked_topo_gen bump (use_rest={use_rest})");

        // Two+ same-topology commits rotate the pre-free `cur_topo` back through `prev_topo`.
        for step in 1..=4 {
            rt.update(|s, _| s.tick = step);
            rt.frame(DT);
            assert_eq!(rt.paint_keep_mismatches(), 0, "use_rest={use_rest} step={step}");
        }
    }
}

/// Regression for #11867: prepending a virtual list before an existing one gives the earlier
/// preorder list a higher slot index. `fill_fits` must still keep `virtual_list_nodes` sorted in
/// ascending slot order so `fast_clean_own` does not sweep across the lower-slot virtual list.
#[test]
fn fast_clean_own_stops_at_virtual_lists_with_non_monotonic_slots() {
    use crate::{GrowthSpec, ScrollSpec, row};
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);

    struct State {
        show_first: bool,
        tick: u32,
    }
    fn vlist(key: &'static str, rows_key: &'static str) -> El {
        let rows = col().key(rows_key).w_full().growth(GrowthSpec::default()).virtual_rows(
            40,
            20.0,
            move |_: &State, at| format!("{key}-{at}").into(),
            move |_: &State, at| el().w_full().h(20.0).child(text(format!("{key} {at}"))),
        );
        col().key(key).w(180.0).h_full().scroll(ScrollSpec { stick_bottom: false }).child(rows)
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = row().w_full().h_full().child(text(format!("t{}", s.tick)).key("tick"));
        if s.show_first {
            root = root.child(vlist("first", "first-rows"));
        }
        root.child(vlist("second", "second-rows"))
    }

    let mut rt = Runtime::new(State { show_first: false, tick: 0 }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.update(|s, tx| { tx.instant(); s.show_first = true; });
    for _ in 0..4 { rt.frame(DT); }

    let first_slot = node_idx(&rt, "first-rows");
    let second_slot = node_idx(&rt, "second-rows");
    assert!(first_slot > second_slot, "expected non-monotonic slots: first={first_slot}, second={second_slot}");
    assert!(rt.core().tree.node(first_slot).virtual_list());
    assert!(rt.core().tree.node(second_slot).virtual_list());

    let wait_fast = |rt: &mut Runtime<State>| {
        (0..8).any(|_| {
            rt.clock += DT;
            rt.paint.keep.or_insert().frame += 1;
            let _ = rt.build();
            assert_eq!(rt.paint_keep_mismatches(), 0);
            let k = rt.core().paint.keep.or_init();
            k.on && k.last_same_topo_fast && k.last_clean_span_fast
        })
    };
    // Non-commit repaints exercise `fast_clean_own` with `stop_vlists = true`.
    assert!(wait_fast(&mut rt), "expected non-commit repaint to take fast_clean_own");
    // Same-topology commits gate `dirty_epochs_clean` on `summary.virtual_list.is_empty()`
    // (`finalize.rs`); verify zero mismatches and that `fast_clean_own` resumes afterward.
    rt.update(|s, tx| { tx.instant(); s.tick = 1; });
    rt.frame(DT);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(!rt.core().paint.keep.or_init().last_clean_span_fast);
    assert!(wait_fast(&mut rt), "expected post-commit repaint to resume fast_clean_own");
}
