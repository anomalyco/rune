//! Runtime certification tests for 16-span (`>= 32`-instance) interior clean spans and balanced
//! `SELF_LAYER` container descent in `UploadPrefixProof`.

#![forbid(unsafe_code)]

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use crate::render::upload::same;
use crate::{Color, Cx, El, Env, LiveText, Runtime, TextStyle, col, el, row, text};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn clean_block(prefix: &str, count: usize) -> El {
    let mut c = col().key(prefix).w_full().gap(1.0);
    for idx in 0..count {
        c = c.child(
            el().key(format!("{prefix}-{idx}"))
                .size(16.0, 4.0)
                .fill(rgb(0.15 + (idx % 5) as f32 * 0.05, 0.25, 0.45)),
        );
    }
    c
}

#[test]
fn self_layer_container_descends_and_certifies_interior_clean_spans() {
    struct LayerShellScene {
        mid: LiveText,
        rotated: bool,
    }

    fn view(s: &LayerShellScene, _: &mut Cx<LayerShellScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let inner = col()
            .key("inner")
            .w_full()
            .gap(2.0)
            .child(clean_block("top", 40))
            .child(
                row().key("dirty-mid").w_full().h(18.0).child(
                    text("seed")
                        .key("dirty-mid-text")
                        .size(200.0, 18.0)
                        .font(font)
                        .color(Color::WHITE)
                        .live_text(&s.mid),
                ),
            )
            .child(clean_block("bot", 40));
        let mut shell = col()
            .key("shell")
            .size(320.0, 600.0)
            .fill(rgb(0.08, 0.09, 0.12))
            .layer_opacity(0.92);
        if s.rotated {
            shell = shell.rotate(0.25);
        }
        shell.child(inner)
    }

    // 1. Balanced in-place `SELF_LAYER` (layer_opacity 0.92) descends and certifies both
    //    40-instance clean blocks (`>= MIN_CLEAN_SPAN_INSTANCES = 32`) as interior clean spans.
    let mut rt = Runtime::new(
        LayerShellScene {
            mid: LiveText::new("v1"),
            rotated: false,
        },
        view,
        (320.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    let prev_insts = rt.instances.clone();
    rt.state.mid.set("v2");
    rt.frame(1.0 / 60.0);

    let proof = rt
        .upload_prefix_proof()
        .expect("balanced SELF_LAYER must produce an UploadPrefixProof");
    assert!(
        proof.span_count >= 2,
        "expected >= 2 interior clean spans inside SELF_LAYER, got {}",
        proof.span_count
    );
    assert!(
        proof.prefix_has_layers,
        "interior spans descended through SELF_LAYER must set prefix_has_layers"
    );
    assert!(
        proof.total_clean_instances() >= 80,
        "expected >= 80 skipped instances across top+bot blocks, got {}",
        proof.total_clean_instances()
    );
    for &sp in proof.clean_spans() {
        assert!(same(
            &rt.instances[sp.start as usize..sp.end as usize],
            &prev_insts[sp.start as usize..sp.end as usize],
        ));
    }

    // 2. Non-in-place rotated `SELF_LAYER` fails closed and certifies zero interior spans inside it.
    let mut rotated = Runtime::new(
        LayerShellScene {
            mid: LiveText::new("b1"),
            rotated: true,
        },
        view,
        (320.0, 600.0),
        Env::new(true, 1.0),
    );
    rotated.set_paint_keep_strict(true);
    rotated.frame(0.0);
    rotated.state.mid.set("b2");
    rotated.frame(1.0 / 60.0);
    let rot_proof = rotated
        .upload_prefix_proof()
        .expect("rotated proof record present");
    assert_eq!(
        rot_proof.span_count, 0,
        "non-in-place rotated SELF_LAYER must fail closed with 0 interior spans"
    );
}

#[test]
fn interior_clean_spans_support_more_than_four_32_instance_spans() {
    struct MultiSpanScene {
        markers: Vec<LiveText>,
    }

    fn view(s: &MultiSpanScene, _: &mut Cx<MultiSpanScene>) -> El {
        let font = TextStyle::new(10.0, 400.0);
        let mut root = col().key("root").size(320.0, 2400.0).gap(1.0);
        for (k, m) in s.markers.iter().enumerate() {
            root = root.child(
                row().key(format!("m-{k}")).w_full().h(12.0).child(
                    text("seed")
                        .key(format!("m-text-{k}"))
                        .size(120.0, 12.0)
                        .font(font)
                        .color(Color::WHITE)
                        .live_text(m),
                ),
            );
            if k + 1 < s.markers.len() {
                root = root.child(clean_block(&format!("blk-{k}"), 36));
            }
        }
        root
    }

    // 9 dirty markers interleaving 8 clean 36-instance blocks (trailing marker keeps suffix_len == 0
    // so all 8 blocks certify as interior clean spans).
    let markers: Vec<LiveText> = (0..9).map(|k| LiveText::new(format!("a{k}"))).collect();
    let mut rt = Runtime::new(
        MultiSpanScene { markers },
        view,
        (320.0, 2400.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    let prev = rt.instances.clone();
    for (k, m) in rt.state.markers.iter().enumerate() {
        m.set(format!("b{k}"));
    }
    rt.core_mut().paint.fast.or_insert().clear_idle_stamp();
    rt.frame(1.0 / 60.0);

    let proof = rt.upload_prefix_proof().expect("multi-span proof");
    assert!(
        proof.span_count >= 8,
        "expected >= 8 interior spans of 36 instances each (raised from old 3-span/64-inst cap), got {}",
        proof.span_count
    );
    for &sp in proof.clean_spans() {
        assert!(same(
            &rt.instances[sp.start as usize..sp.end as usize],
            &prev[sp.start as usize..sp.end as usize],
        ));
    }
}

#[test]
fn same_frame_second_build_before_gpu_upload_emits_no_candidate() {
    struct TwoPassScene {
        label: LiveText,
    }

    fn view(s: &TwoPassScene, _: &mut Cx<TwoPassScene>) -> El {
        col()
            .key("root")
            .size(320.0, 800.0)
            .gap(1.0)
            .child(clean_block("head", 48))
            .child(
                row().key("mid").w_full().h(18.0).child(
                    text("seed")
                        .key("mid-text")
                        .size(120.0, 18.0)
                        .font(TextStyle::new(11.0, 400.0))
                        .color(Color::WHITE)
                        .live_text(&s.label),
                ),
            )
            .child(clean_block("tail", 48))
    }

    let mut rt = Runtime::new(
        TwoPassScene {
            label: LiveText::new("frame-0"),
        },
        view,
        (320.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let proof0 = rt.core().upload_prefix_proof(false);
    let paint0 = rt.core().paint_count();
    let len0 = rt.instances.len();
    rt.core_mut()
        .note_upload_prefix_submitted(paint0, proof0, len0);

    // Frame 1 Pass #1 builds (without submitting to GPU).
    rt.state.label.set("pass-1");
    rt.frame(1.0 / 60.0);
    let pass1_gen = rt
        .core()
        .upload_prefix_proof(false)
        .expect("pass-1 proof")
        .next_stream_gen;
    assert_ne!(pass1_gen, 0);

    // Frame 1 Pass #2 rebuilds in the same frame before GPU upload: must NOT anchor to Pass #1's
    // unsubmitted generation (emits `NoCandidate` with `base_stream_gen == 0` instead).
    rt.core_mut().build();
    let proof2 = rt.core().upload_prefix_proof(false).expect("pass-2 proof");
    assert_eq!(
        proof2.base_stream_gen, 0,
        "same-frame 2nd build before GPU upload must emit NoCandidate, not Pass #1 gen {pass1_gen}"
    );
    assert_eq!(proof2.prefix_len, 0);
    assert_eq!(proof2.suffix_len, 0);
}

#[test]
fn post_unchanged_loop_only_preserves_uploaded_baseline_paint() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(320.0, 800.0)
            .gap(1.0)
            .child(clean_block("body", 80))
    }

    let mut rt = Runtime::new((), view, (320.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let paint0 = rt.core().paint_count();
    let len0 = rt.instances.len();
    let proof0 = rt.core().upload_prefix_proof(false).expect("frame-0 proof");
    rt.core_mut()
        .note_upload_prefix_submitted(paint0, Some(proof0), len0);

    // Next frame runs `build()` (advancing `paint_count()` to `paint0 + 1`), produces bit-identical
    // bytes (`Unchanged`), skips GPU upload, and restores the uploaded upload-prefix anchor.
    rt.core_mut().build();
    assert_eq!(rt.core().paint_count(), paint0 + 1);
    rt.core_mut().restore_unchanged_upload_prefix();

    // Post-`Unchanged` `LoopOnly` #1 must anchor to `paint0` (matching the renderer's shadow).
    rt.core_mut().note_upload_prefix_loop_patch(&[0]);
    assert_eq!(rt.core().upload_baseline_paint(true), paint0);
    assert_eq!(rt.core().upload_baseline_paint(false), paint0 + 1);
    let loop_proof1 = rt.core().upload_prefix_proof(true).expect("loop-1 proof");
    assert_eq!(loop_proof1.base_paint, paint0);
    assert_eq!(loop_proof1.base_stream_gen, proof0.next_stream_gen);

    // Submit `LoopOnly` #1 with `upload_baseline_paint(true)` (`paint0`) and chain `LoopOnly` #2.
    rt.core_mut()
        .note_upload_prefix_submitted(paint0, Some(loop_proof1), len0);
    rt.core_mut().note_upload_prefix_loop_patch(&[0]);
    assert_eq!(rt.core().upload_baseline_paint(true), paint0);
    let loop_proof2 = rt.core().upload_prefix_proof(true).expect("loop-2 proof");
    assert_eq!(loop_proof2.base_paint, paint0);
    assert_eq!(loop_proof2.base_stream_gen, loop_proof1.next_stream_gen);
}

#[test]
fn hold_promotion_splice_preserves_disjoint_interior_clean_spans() {
    use std::cell::Cell;
    use std::rc::Rc;
    use crate::el::PassiveShapeMode;
    use crate::runtime::RuntimeCore;

    struct HoldSpanScene {
        head: LiveText,
        rev: Rc<Cell<u64>>,
        extra: Rc<Cell<bool>>,
    }

    fn view(s: &HoldSpanScene, _: &mut Cx<HoldSpanScene>) -> El {
        let rev = Rc::clone(&s.rev);
        let extra = Rc::clone(&s.extra);
        let font = TextStyle::new(11.0, 400.0);
        col()
            .key("root")
            .size(320.0, 640.0)
            .fill(rgb(0.08, 0.09, 0.12))
            .child(
                text("h0")
                    .key("early-dirty")
                    .size(160.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.head),
            )
            .child(clean_block("mid-clean", 80))
            .child(
                el().key("tail-chart")
                    .size(160.0, 24.0)
                    .shape_with_rev(Rc::clone(&s.rev), move |[_w, h], _, sh| {
                        let sh = sh
                            .rect([0.0, 0.0, 16.0 + rev.get() as f32 * 4.0, h], rgb(0.9, 0.4, 0.2))
                            .rect([64.0, 0.0, 12.0, h], rgb(0.2, 0.7, 0.9));
                        if extra.get() {
                            sh.rect([100.0, 0.0, 10.0, h], rgb(0.5, 0.8, 0.3))
                        } else {
                            sh
                        }
                    }),
            )
    }

    let rev = Rc::new(Cell::new(0u64));
    let extra = Rc::new(Cell::new(false));
    let mut rt = Runtime::new(
        HoldSpanScene {
            head: LiveText::new("h0"),
            rev: Rc::clone(&rev),
            extra: Rc::clone(&extra),
        },
        view,
        (320.0, 640.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    let prev0 = rt.instances.clone();
    let paint0 = rt.core().paint_count();
    let proof0 = rt.core().upload_prefix_proof(false).expect("frame-0 proof");
    rt.core_mut()
        .note_upload_prefix_submitted(paint0, Some(proof0), prev0.len());

    // 1. Same-arity early LiveText ("h0" -> "h1") stops leading prefix (< 64) while `mid-clean`
    //    and held `tail-chart` certify as a trailing suffix (`suffix_len >= 80`) during Hold;
    //    promoting `tail-chart` with a variable-arity +1 shift invalidates `suffix_len` and must
    //    salvage `mid-clean` into `promoted.span_count >= 1`.
    rt.state.head.set("h1");
    extra.set(true);
    rev.set(1);
    RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| {
            r.frame(1.0 / 60.0);
        },
    );
    let hold_proof = rt
        .core()
        .upload_prefix_proof(false)
        .expect("hold frame proof");
    assert!(hold_proof.prefix_len < 64);
    assert!(
        hold_proof.suffix_len >= 80,
        "same-arity Hold frame must certify trailing mid-clean + tail-chart as suffix (got {})",
        hold_proof.suffix_len
    );

    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt.core().last_repaint_spliced());
    let promoted = rt
        .core()
        .upload_prefix_proof(false)
        .expect("promoted splice proof");
    assert_eq!(promoted.base_stream_gen, proof0.next_stream_gen);
    assert!(
        promoted.span_count >= 1,
        "promoted Hold splice must salvage disjoint clean_spans from Hold suffix (got span_count=0)"
    );
    assert!(promoted.total_clean_instances() >= 64);
    for &sp in promoted.clean_spans() {
        assert!(same(
            &rt.instances[sp.start as usize..sp.end as usize],
            &prev0[sp.start as usize..sp.end as usize],
        ));
    }

    // 2. Variable-arity trailing LiveText ("t0" -> "t12") alongside same-arity early LiveText
    //    ("h0" -> "h1") changes instance length during Hold so `suffix_len == 0` and Hold
    //    directly certifies `mid-clean` as an interior clean span (`hold_proof.span_count >= 1`),
    //    which variable-arity `tail-chart` promotion preserves disjointly.
    struct DirectSpanHoldScene {
        head: LiveText,
        tail: LiveText,
        rev: Rc<Cell<u64>>,
        extra: Rc<Cell<bool>>,
    }
    fn direct_view(s: &DirectSpanHoldScene, _: &mut Cx<DirectSpanHoldScene>) -> El {
        let rev = Rc::clone(&s.rev);
        let extra = Rc::clone(&s.extra);
        let font = TextStyle::new(11.0, 400.0);
        col()
            .key("root")
            .size(320.0, 640.0)
            .fill(rgb(0.08, 0.09, 0.12))
            .child(
                text("h0")
                    .key("early-dirty")
                    .size(160.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.head),
            )
            .child(clean_block("mid-clean", 80))
            .child(
                el().key("tail-chart")
                    .size(160.0, 24.0)
                    .shape_with_rev(Rc::clone(&s.rev), move |[_w, h], _, sh| {
                        let sh = sh
                            .rect([0.0, 0.0, 16.0 + rev.get() as f32 * 4.0, h], rgb(0.9, 0.4, 0.2))
                            .rect([64.0, 0.0, 12.0, h], rgb(0.2, 0.7, 0.9));
                        if extra.get() {
                            sh.rect([100.0, 0.0, 10.0, h], rgb(0.5, 0.8, 0.3))
                        } else {
                            sh
                        }
                    }),
            )
            .child(
                text("t0")
                    .key("tail-dirty")
                    .size(160.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.tail),
            )
    }
    let rev2 = Rc::new(Cell::new(0u64));
    let extra2 = Rc::new(Cell::new(false));
    let mut rt2 = Runtime::new(
        DirectSpanHoldScene {
            head: LiveText::new("h0"),
            tail: LiveText::new("t0"),
            rev: Rc::clone(&rev2),
            extra: Rc::clone(&extra2),
        },
        direct_view,
        (320.0, 640.0),
        Env::new(true, 1.0),
    );
    rt2.set_paint_keep_strict(true);
    rt2.set_paint_keep_copies(true);
    rt2.frame(0.0);
    let prev2 = rt2.instances.clone();
    let paint2 = rt2.core().paint_count();
    let proof2 = rt2.core().upload_prefix_proof(false).expect("frame-0 proof");
    rt2.core_mut()
        .note_upload_prefix_submitted(paint2, Some(proof2), prev2.len());

    rt2.state.head.set("h1");
    rt2.state.tail.set("t12");
    extra2.set(true);
    rev2.set(1);
    RuntimeCore::with_passive_shape_mode_in(
        &mut rt2,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| {
            r.frame(1.0 / 60.0);
        },
    );
    let hold_proof2 = rt2
        .core()
        .upload_prefix_proof(false)
        .expect("direct-span hold proof");
    assert!(hold_proof2.prefix_len < 64);
    assert_eq!(hold_proof2.suffix_len, 0);
    assert!(hold_proof2.span_count >= 1);

    assert!(rt2.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt2.core().last_repaint_spliced());
    let promoted2 = rt2
        .core()
        .upload_prefix_proof(false)
        .expect("direct-span promoted proof");
    assert_eq!(promoted2.base_stream_gen, proof2.next_stream_gen);
    assert!(promoted2.span_count >= 1);
    assert!(promoted2.total_clean_instances() >= 64);
    for &sp in promoted2.clean_spans() {
        assert!(same(
            &rt2.instances[sp.start as usize..sp.end as usize],
            &prev2[sp.start as usize..sp.end as usize],
        ));
    }
}
