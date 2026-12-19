//! End-to-end `PaintKeep` regression tests for accepting clean apply intervals that cross
//! adjacent in-place `ReusedSpan`s (including the split-sibling retained-splice layout from
//! `#10082`), clearing and recovering across index-shifting splices, and staying sound across
//! text, cold-visual, `backdrop_blur`, and lifted (`.raise()`) siblings.

#![forbid(unsafe_code)]

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::{Color, Cx, El, Env, RetainedRegion, Runtime, col, el, text};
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
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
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
        let total = 2 * half + 6;
        let lamp_idx = half + 3;
        let expected_spans = [
            (0u32, lamp_idx as u32),
            ((lamp_idx + 1) as u32, total as u32),
        ];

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
                // root, body, pre-run, host container, post-run, tail+footer.
                assert_eq!(
                    rt.core().commit.memo_reuse.last_reused_spans,
                    6,
                    "{label}: reused spans"
                );
                assert_eq!(
                    rt.core().commit.memo_reuse.last_reused_nodes,
                    total - 1,
                    "{label}: reused nodes"
                );
                let k = rt.core().paint.keep.or_init();
                assert!(k.on, "{label}: paint keep must stay active");
                assert!(k.last_same_topo_fast, "{label}: same_topo_fast");
                assert_eq!(
                    k.same_topo_clean_spans(),
                    &expected_spans,
                    "{label}: both clean intervals across adjacent reuse spans must survive"
                );
                if step >= 2 {
                    assert!(k.last_clean_span_fast, "{label}: clean_span_fast");
                }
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
    let base_total = 2 * half + 6;
    let lamp_idx = half + 3;
    let expected_spans = [
        (0u32, lamp_idx as u32),
        ((lamp_idx + 1) as u32, base_total as u32),
    ];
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
            if expect_same_topo {
                assert_eq!(
                    k.same_topo_clean_spans(),
                    &expected_spans,
                    "{label}: clean_spans"
                );
                assert!(k.last_clean_span_fast, "{label}: clean_span_fast");
            } else {
                assert!(
                    k.same_topo_clean_spans().is_empty(),
                    "{label}: shifted splice must clear clean_spans, got {:?}",
                    k.same_topo_clean_spans()
                );
                assert!(
                    !k.last_clean_span_fast,
                    "{label}: shifted splice must not use fast clean spans"
                );
            }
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

    for (tag, variant, unfit_key, expect_fast_clean) in [
        ("text-cold-blur", Variant::TextColdBlur, "blur", true),
        ("lifted", Variant::Lifted, "lifted", false),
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
        let total = rt_verify.core().tree.nodes.len();
        let lamp_idx = node_idx(&rt_verify, "lamp");
        let unfit_idx = node_idx(&rt_verify, unfit_key);
        let expected_spans = [
            (0u32, lamp_idx as u32),
            ((lamp_idx + 1) as u32, total as u32),
        ];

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
                if matches!(variant, Variant::TextColdBlur) {
                    assert_eq!(
                        rt.core().commit.memo_reuse.last_reused_spans,
                        11,
                        "{label}: text/cold/blur must split sibling reuse spans"
                    );
                }
                let k = rt.core().paint.keep.or_init();
                assert!(k.on, "{label}: paint keep active");
                assert!(k.last_same_topo_fast, "{label}: same_topo_fast");
                assert_eq!(
                    k.same_topo_clean_spans(),
                    &expected_spans,
                    "{label}: clean_spans"
                );
                if step >= 2 {
                    assert_eq!(
                        k.last_clean_span_fast, expect_fast_clean,
                        "{label}: clean_span_fast"
                    );
                }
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
