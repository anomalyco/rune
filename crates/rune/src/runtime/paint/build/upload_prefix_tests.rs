//! Cross-platform runtime proof tests for balanced layered prefixes, `has_lifted` / `has_raise`
//! stop boundaries, and custom layer-mask boundaries (`UploadPrefixProof`).

#![forbid(unsafe_code)]

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;

use crate::render::upload::{BLOCK, same};
use crate::{
    Color, Cx, Cycle, El, Env, LiveShape, LiveText, Runtime, Shape, TextStyle, canvas_live, col,
    el, row, text,
};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

#[test]
fn runtime_admits_balanced_layered_prefix_and_sets_prefix_has_layers() {
    struct LayeredScene {
        tail: LiveText,
    }
    fn view(s: &LayeredScene, _: &mut Cx<LayeredScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let mut list = col().key("list").w_full().gap(2.0);
        for idx in 0..48usize {
            let mut r = row()
                .key(format!("lr-{idx}"))
                .w_full()
                .h(5.0)
                .gap(2.0)
                .fill(rgb(0.12, 0.14, 0.20))
                .child(
                    el().key(format!("la-{idx}"))
                        .size(5.0, 4.0)
                        .fill(rgb(0.8, 0.3, 0.4)),
                )
                .child(
                    el().key(format!("lb-{idx}"))
                        .size(6.0, 4.0)
                        .fill(rgb(0.3, 0.7, 0.8)),
                );
            // Every 8th row wraps multiple children in an opacity layer (`Kind::Layer..Kind::LayerEnd`).
            if idx % 8 == 2 {
                r = r.opacity(0.75);
            }
            list = list.child(r);
        }
        let tail_card = row()
            .key("tail")
            .w_full()
            .h(20.0)
            .fill(rgb(0.18, 0.15, 0.24))
            .child(
                text("seed")
                    .key("tail_text")
                    .size(220.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.tail),
            );
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.10))
            .child(list)
            .child(tail_card)
    }

    let dt = 1.0 / 60.0;
    for copies_mode in [false, true] {
        let mut rt = Runtime::new(
            LayeredScene {
                tail: LiveText::new("v0"),
            },
            view,
            (320.0, 360.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(copies_mode);
        rt.frame(0.0);
        let prev = rt.instances.clone();
        assert!(
            prev.iter()
                .any(|inst| inst.kind() == Some(crate::render::Kind::Layer)),
            "scene must emit at least one Kind::Layer"
        );

        rt.state.tail.set("v1 streaming after balanced layers");
        rt.frame(dt);
        let proof = rt
            .upload_prefix_proof()
            .expect("balanced layered prefix proof");
        assert!(
            proof.prefix_len >= 2 * BLOCK,
            "copies={copies_mode}: expected large layered prefix, got {}",
            proof.prefix_len
        );
        assert!(
            proof.prefix_has_layers,
            "copies={copies_mode}: proof must record prefix_has_layers = true"
        );
        assert!(same(
            &rt.instances[..proof.prefix_len],
            &prev[..proof.prefix_len]
        ));
    }
}

#[test]
fn runtime_certifies_prefix_up_to_raised_node_and_stops_cleanly() {
    #[derive(Clone, Copy)]
    enum RaisePos {
        FirstChild,
        MiddleBeforeTail,
        AfterTail,
    }
    struct RaisedScene {
        pos: RaisePos,
        tail: LiveText,
    }
    fn view(s: &RaisedScene, _: &mut Cx<RaisedScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let mut list = col().key("list").w_full().gap(2.0);
        for idx in 0..48usize {
            list = list.child(
                row()
                    .key(format!("rr-{idx}"))
                    .w_full()
                    .h(4.0)
                    .fill(rgb(0.12, 0.14, 0.20))
                    .child(
                        el().key(format!("ra-{idx}"))
                            .size(4.0, 4.0)
                            .fill(rgb(0.7, 0.3, 0.4)),
                    )
                    .child(
                        el().key(format!("rb-{idx}"))
                            .size(6.0, 4.0)
                            .fill(rgb(0.3, 0.6, 0.8)),
                    ),
            );
        }
        let raised_badge = el()
            .key("raised_badge")
            .raise()
            .size(52.0, 16.0)
            .fill(rgb(0.95, 0.35, 0.20));
        let tail_card = row()
            .key("tail")
            .w_full()
            .h(20.0)
            .fill(rgb(0.18, 0.15, 0.24))
            .child(
                text("seed")
                    .key("tail_live")
                    .size(200.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.tail),
            );
        let root = col()
            .key("root")
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.10));
        match s.pos {
            RaisePos::FirstChild => root.child(raised_badge).child(list).child(tail_card),
            RaisePos::MiddleBeforeTail => root.child(list).child(raised_badge).child(tail_card),
            RaisePos::AfterTail => root.child(list).child(tail_card).child(raised_badge),
        }
    }

    let dt = 1.0 / 60.0;
    for copies_mode in [false, true] {
        // 1. Raised node as first child of root stops at prefix_len == 0.
        let mut rt_first = Runtime::new(
            RaisedScene {
                pos: RaisePos::FirstChild,
                tail: LiveText::new("v0"),
            },
            view,
            (320.0, 360.0),
            Env::new(true, 1.0),
        );
        rt_first.set_paint_keep_strict(true);
        rt_first.set_paint_keep_copies(copies_mode);
        rt_first.frame(0.0);
        rt_first.state.tail.set("v1"); rt_first.core_mut().paint.fast.or_insert().clear_idle_stamp();
        rt_first.frame(dt);
        assert_eq!(
            rt_first
                .upload_prefix_proof()
                .expect("first-child raised proof")
                .prefix_len,
            0
        );

        // 2. Raised node in the middle (tree_order == true) certifies the entire static list before it.
        let mut rt_mid = Runtime::new(
            RaisedScene {
                pos: RaisePos::MiddleBeforeTail,
                tail: LiveText::new("v0"),
            },
            view,
            (320.0, 360.0),
            Env::new(true, 1.0),
        );
        rt_mid.set_paint_keep_strict(true);
        rt_mid.set_paint_keep_copies(copies_mode);
        rt_mid.frame(0.0);
        let prev_mid = rt_mid.instances.clone();
        rt_mid.state.tail.set("v1 streaming after middle raised"); rt_mid.core_mut().paint.fast.or_insert().clear_idle_stamp();
        rt_mid.frame(dt);
        let p_mid = rt_mid.upload_prefix_proof().expect("middle raised proof");
        assert!(p_mid.prefix_len >= 2 * BLOCK, "got {}", p_mid.prefix_len);
        assert!(same(
            &rt_mid.instances[..p_mid.prefix_len],
            &prev_mid[..p_mid.prefix_len]
        ));

        // 3. Raised node after tail certifies the entire static list before dirty tail.
        let mut rt_after = Runtime::new(
            RaisedScene {
                pos: RaisePos::AfterTail,
                tail: LiveText::new("v0"),
            },
            view,
            (320.0, 360.0),
            Env::new(true, 1.0),
        );
        rt_after.set_paint_keep_strict(true);
        rt_after.set_paint_keep_copies(copies_mode);
        rt_after.frame(0.0);
        let prev_after = rt_after.instances.clone();
        rt_after.state.tail.set("v1 streaming with trailing raised"); rt_after.core_mut().paint.fast.or_insert().clear_idle_stamp();
        rt_after.frame(dt);
        let p_after = rt_after
            .upload_prefix_proof()
            .expect("trailing raised proof");
        assert!(
            p_after.prefix_len >= 2 * BLOCK,
            "got {}",
            p_after.prefix_len
        );
        assert!(same(
            &rt_after.instances[..p_after.prefix_len],
            &prev_after[..p_after.prefix_len]
        ));
    }
}

#[test]
fn runtime_stops_prefix_before_custom_layer_mask_and_admits_prior_subtrees() {
    struct MaskScene {
        tail: LiveText,
    }
    fn view(s: &MaskScene, _: &mut Cx<MaskScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let mut list = col().key("list").w_full().gap(2.0);
        for idx in 0..48usize {
            list = list.child(
                row()
                    .key(format!("mr-{idx}"))
                    .w_full()
                    .h(4.0)
                    .fill(rgb(0.12, 0.14, 0.20))
                    .child(
                        el().key(format!("ma-{idx}"))
                            .size(4.0, 4.0)
                            .fill(rgb(0.7, 0.3, 0.4)),
                    )
                    .child(
                        el().key(format!("mb-{idx}"))
                            .size(6.0, 4.0)
                            .fill(rgb(0.3, 0.6, 0.8)),
                    ),
            );
        }
        let masked_footer = row()
            .key("masked_footer")
            .w_full()
            .h(24.0)
            .fill(rgb(0.18, 0.15, 0.24))
            .mask_fade_y(0.15, 0.15)
            .child(
                text("seed")
                    .key("masked_tail")
                    .size(200.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.tail),
            );
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.10))
            .child(list)
            .child(masked_footer)
    }

    let dt = 1.0 / 60.0;
    let mut rt = Runtime::new(
        MaskScene {
            tail: LiveText::new("v0"),
        },
        view,
        (320.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    let prev = rt.instances.clone();
    assert!(
        !rt.core().layer_masks().is_empty(),
        "scene must emit a layer mask"
    );
    let mask_inst = rt.core().layer_masks()[0].layer_instance as usize;

    rt.state.tail.set("v1 inside masked footer");
    rt.frame(dt);
    let proof = rt
        .upload_prefix_proof()
        .expect("prefix proof before layer mask");
    assert!(
        proof.prefix_len >= 2 * BLOCK && proof.prefix_len <= mask_inst,
        "expected prefix in [{}..={mask_inst}], got {}",
        2 * BLOCK,
        proof.prefix_len
    );
    assert!(same(
        &rt.instances[..proof.prefix_len],
        &prev[..proof.prefix_len]
    ));
}

fn static_rows(prefix: &str, count: usize) -> El {
    let mut list = col().key(format!("{prefix}_list")).w_full().gap(2.0);
    for idx in 0..count {
        list = list.child(
            row()
                .key(format!("{prefix}-r-{idx}"))
                .w_full()
                .h(4.0)
                .fill(rgb(0.12, 0.14, 0.20))
                .child(
                    el().key(format!("{prefix}-a-{idx}"))
                        .size(4.0, 4.0)
                        .fill(rgb(0.7, 0.3, 0.4)),
                )
                .child(
                    el().key(format!("{prefix}-b-{idx}"))
                        .size(6.0, 4.0)
                        .fill(rgb(0.3, 0.6, 0.8)),
                ),
        );
    }
    list
}

fn bar_shape(phase: u32, count: usize, width: f32, height: f32, mut shape: Shape) -> Shape {
    let step = (width / (count.max(1) as f32 + 1.0)).max(2.0);
    for k in 0..count {
        let h_frac = 0.25 + (((phase as usize + k * 3) % 7) as f32) * 0.1;
        let bh = ((height - 2.0) * h_frac).max(2.0);
        let x = k as f32 * step + 1.0;
        let y = (height - bh - 1.0).max(1.0);
        shape = shape.rect([x, y, (step * 0.65).max(2.0), bh], rgb(0.25, 0.78, 0.45));
    }
    shape
}

#[test]
fn runtime_loop_step_syncs_stream_gen_and_clamps_next_build_prefix_to_loop_dirty_min() {
    const STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];
    struct LoopScene {
        chart_rev: Rc<Cell<u64>>,
        tail: LiveText,
    }
    fn view(s: &LoopScene, _: &mut Cx<LoopScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let rev = Rc::clone(&s.chart_rev);
        let rev_c = Rc::clone(&s.chart_rev);
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.10))
            .child(static_rows("lead", 48))
            .child(
                el().key("loop_chart")
                    .size(160.0, 16.0)
                    .shape_with_rev(rev, move |[w, h], _, sh| {
                        bar_shape(rev_c.get() as u32, 3, w, h, sh)
                    }),
            )
            .child(static_rows("mid", 32))
            .child(
                el().key("dot")
                    .size(10.0, 10.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .cycle(Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: STOPS,
                        still: 0.5,
                        fps: Cycle::DISPLAY_RATE,
                    }),
            )
            .child(
                text("seed")
                    .key("tail_text")
                    .size(200.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.tail),
            )
    }

    let dt = 1.0 / 60.0;
    for copies_mode in [false, true] {
        let chart_rev = Rc::new(Cell::new(0u64));
        let mut rt = Runtime::new(
            LoopScene {
                chart_rev: Rc::clone(&chart_rev),
                tail: LiveText::new("v0"),
            },
            view,
            (320.0, 640.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(copies_mode);
        rt.wall_start = Some(crate::time::now());
        assert!(rt.frame(0.0), "continuous cycle animates");

        let p0 = rt.upload_prefix_proof().expect("seed build proof");
        assert_eq!(p0.next_stream_gen & (1u64 << 63), 0);

        // 1. First loop_step patches the spinner dot AND splices the versioned chart in place,
        //    preserving a synchronized bit-63 stream_gen and recording `loop_dirty_min_inst` at
        //    the earlier chart slot (ahead of `mid` rows and `dot`).
        chart_rev.set(1);
        let patched1 = rt.core_mut().loop_step(dt).expect("loop_step #1");
        assert!(patched1.len() >= 4, "expected chart + dot patched slots");
        let loop_p1 = rt
            .core()
            .upload_prefix_proof(true)
            .expect("synchronized loop proof #1");
        assert_eq!(loop_p1.base_stream_gen, p0.next_stream_gen);
        assert_ne!(loop_p1.next_stream_gen & (1u64 << 63), 0);
        assert_eq!((loop_p1.prefix_len, loop_p1.suffix_len), (0, 0));
        let min_slot = patched1[0] as usize;
        assert_eq!(
            rt.core().paint.fast.or_init().upload_prefix.loop_dirty_min_inst,
            min_slot
        );

        // 2. Second consecutive loop_step chains cleanly from loop_p1.next_stream_gen.
        let patched2 = rt.core_mut().loop_step(dt).expect("loop_step #2");
        assert!(!patched2.is_empty());
        let loop_p2 = rt
            .core()
            .upload_prefix_proof(true)
            .expect("synchronized loop proof #2");
        assert_eq!(loop_p2.base_stream_gen, loop_p1.next_stream_gen);
        assert_ne!(loop_p2.next_stream_gen, loop_p1.next_stream_gen);
        assert_eq!(
            rt.core().paint.fast.or_init().upload_prefix.loop_dirty_min_inst,
            min_slot
        );

        // 3. Very next normal build() chains from loop_p2.next_stream_gen (no NoCandidate!)
        //    and clamps certified prefix_len strictly <= `loop_dirty_min_inst`.
        let post_loop = rt.instances.clone();
        rt.state.tail.set("v1 after two loop steps");
        rt.frame(dt);
        let p_build = rt
            .upload_prefix_proof()
            .expect("post-loop build must emit synchronized proof");
        assert_eq!(
            p_build.base_stream_gen, loop_p2.next_stream_gen,
            "copies={copies_mode}: post-loop build must chain from loop_step stream_gen"
        );
        assert!(
            p_build.prefix_len >= 2 * BLOCK && p_build.prefix_len <= min_slot,
            "copies={copies_mode}: prefix {} must be in [{}..={min_slot}]",
            p_build.prefix_len,
            2 * BLOCK
        );
        assert!(same(
            &rt.instances[..p_build.prefix_len],
            &post_loop[..p_build.prefix_len]
        ));
    }
}

#[test]
fn runtime_in_place_shape_splices_preserve_prefix_and_suffix_proofs() {
    struct SpliceScene {
        ls: LiveShape,
        passive_rev: Rc<Cell<u64>>,
        passive_bars: Rc<Cell<usize>>,
        tail_accent: Color,
    }
    fn view(s: &SpliceScene, _: &mut Cx<SpliceScene>) -> El {
        let rev = Rc::clone(&s.passive_rev);
        let rev_c = Rc::clone(&s.passive_rev);
        let bars = Rc::clone(&s.passive_bars);
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.10))
            .child(static_rows("lead", 48))
            .child(canvas_live(&s.ls).key("active_chart").size(160.0, 16.0))
            .child(
                el().key("passive_chart")
                    .size(160.0, 16.0)
                    .shape_with_rev(rev, move |[w, h], _, sh| {
                        bar_shape(rev_c.get() as u32, bars.get(), w, h, sh)
                    }),
            )
            .child(static_rows("trail", 32))
            .child(el().key("tail_pip").size(12.0, 12.0).fill(s.tail_accent))
    }

    let dt = 1.0 / 60.0;
    let ls = LiveShape::new(bar_shape(0, 4, 160.0, 16.0, Shape::new()));
    let passive_rev = Rc::new(Cell::new(0u64));
    let passive_bars = Rc::new(Cell::new(3usize));
    let mut rt = Runtime::new(
        SpliceScene {
            ls: ls.clone(),
            passive_rev: Rc::clone(&passive_rev),
            passive_bars: Rc::clone(&passive_bars),
            tail_accent: rgb(0.2, 0.5, 0.9),
        },
        view,
        (320.0, 640.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);

    let build0 = rt.core().tree.build_gen;
    let p0 = rt.upload_prefix_proof().expect("seed proof");
    let prev0 = rt.instances.clone();

    // 1. Active LiveShape in-place splice (`delta == 0`) skips build() and certifies BOTH prefix
    //    (leading 48 rows) AND suffix (trailing 32 rows + tail_pip).
    assert!(ls.set(bar_shape(1, 4, 160.0, 16.0, Shape::new())));
    rt.frame(dt);
    assert_eq!(
        rt.core().tree.build_gen,
        build0,
        "active splice must skip build()"
    );
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 1);
    let p_active = rt.upload_prefix_proof().expect("active splice proof");
    assert_eq!(p_active.base_stream_gen, p0.next_stream_gen);
    assert!(
        p_active.prefix_len >= 2 * BLOCK,
        "got {}",
        p_active.prefix_len
    );
    assert!(p_active.suffix_len >= BLOCK, "got {}", p_active.suffix_len);
    assert!(same(
        &rt.instances[..p_active.prefix_len],
        &prev0[..p_active.prefix_len]
    ));
    let s0 = rt.instances.len() - p_active.suffix_len;
    assert!(same(&rt.instances[s0..], &prev0[s0..]));

    // 2. Passive `shape_with_rev` splice with `delta != 0` (3 -> 6 bars) emits a valid prefix
    //    proof (`suffix_len == 0`) chained directly off `p_active.next_stream_gen`.
    let prev1 = rt.instances.clone();
    passive_bars.set(6);
    passive_rev.set(1);
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt.core().paint.fast.or_init().last_repaint_spliced);
    let p_delta = rt.upload_prefix_proof().expect("delta!=0 splice proof");
    assert_eq!(p_delta.base_stream_gen, p_active.next_stream_gen);
    assert_eq!(p_delta.base_len, prev1.len());
    assert_ne!(rt.instances.len(), prev1.len());
    assert!(
        p_delta.prefix_len >= 2 * BLOCK,
        "got {}",
        p_delta.prefix_len
    );
    assert_eq!(
        p_delta.suffix_len, 0,
        "length-changing splice must set suffix_len == 0"
    );
    assert!(same(
        &rt.instances[..p_delta.prefix_len],
        &prev1[..p_delta.prefix_len]
    ));

    // 3. Subsequent full build() chains off `p_delta.next_stream_gen` with a valid prefix hit.
    let prev2 = rt.instances.clone();
    rt.update(|s, tx| {
        s.tail_accent = rgb(0.95, 0.35, 0.20);
        tx.instant();
    });
    rt.frame(dt);
    assert_eq!(rt.core().tree.build_gen, build0 + 1);
    let p_after = rt.upload_prefix_proof().expect("post-splice build proof");
    assert_eq!(p_after.base_stream_gen, p_delta.next_stream_gen);
    assert!(
        p_after.prefix_len >= 2 * BLOCK && p_after.prefix_len <= p_active.prefix_len,
        "expected prefix in [{}..={}], got {}",
        2 * BLOCK,
        p_active.prefix_len,
        p_after.prefix_len
    );
    assert!(same(
        &rt.instances[..p_after.prefix_len],
        &prev2[..p_after.prefix_len]
    ));
}

#[test]
fn runtime_paint_order_reordered_sibling_certifies_full_prefix_past_unchanged_subtree() {
    struct OrderScene {
        composer_accent: Color,
        composer_text: LiveText,
    }
    fn view(s: &OrderScene, _: &mut Cx<OrderScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let side_toggle = el()
            .key("side_toggle")
            .paint_order(1)
            .size(20.0, 20.0)
            .fill(rgb(0.22, 0.25, 0.35));
        let header_overlay = el()
            .key("session_header_overlay")
            .paint_order(1)
            .size(120.0, 14.0)
            .fill(rgb(0.18, 0.22, 0.30));
        let main_content = col()
            .key("main_content")
            .w_full()
            .child(header_overlay)
            .child(static_rows("timeline", 56));
        let composer = row()
            .key("composer")
            .w_full()
            .h(22.0)
            .fill(s.composer_accent)
            .child(
                text("seed")
                    .key("composer_live")
                    .size(200.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.composer_text),
            );
        let bg_underlay = el()
            .key("bg_underlay")
            .paint_order(-1)
            .size(10.0, 10.0)
            .fill(rgb(0.08, 0.09, 0.12));
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.10))
            .child(side_toggle)
            .child(main_content)
            .child(composer)
            .child(bg_underlay)
    }

    let dt = 1.0 / 60.0;
    for copies_mode in [false, true] {
        let mut rt = Runtime::new(
            OrderScene {
                composer_accent: rgb(0.18, 0.15, 0.24),
                composer_text: LiveText::new("v0"),
            },
            view,
            (320.0, 480.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(copies_mode);
        rt.frame(0.0);
        assert!(rt.core().paint.fast.or_init().last_build_tree_order);

        // 1. Streaming text edit in composer certifies past early `.paint_order(1)` siblings
        //    (`side_toggle` and `session_header_overlay`) across the entire 56-row timeline.
        let prev = rt.instances.clone();
        rt.state
            .composer_text
            .set("v1 streaming with paint_order(1) ahead");
        rt.core_mut().paint.fast.or_insert().clear_idle_stamp(); rt.frame(dt);
        let proof = rt.upload_prefix_proof().expect("paint_order frame proof");
        assert!(
            proof.prefix_len >= 2 * BLOCK,
            "copies={copies_mode}: expected prefix past timeline (>= {}), got {}",
            2 * BLOCK,
            proof.prefix_len
        );
        assert!(same(
            &rt.instances[..proof.prefix_len],
            &prev[..proof.prefix_len]
        ));

        // 2. Same-length edit in composer certifies BOTH leading timeline prefix AND trailing
        //    `.paint_order(1)` `side_toggle` suffix.
        let prev_same = rt.instances.clone();
        rt.update(|s, tx| {
            s.composer_accent = rgb(0.30, 0.20, 0.42);
            tx.instant();
        });
        rt.frame(dt);
        let p_same = rt
            .upload_prefix_proof()
            .expect("paint_order same-len proof");
        assert!(p_same.prefix_len >= 2 * BLOCK);
        assert!(
            p_same.suffix_len >= 1,
            "copies={copies_mode}: trailing paint_order(1) side_toggle must certify in suffix"
        );
        assert!(same(
            &rt.instances[..p_same.prefix_len],
            &prev_same[..p_same.prefix_len]
        ));
        let s0 = rt.instances.len() - p_same.suffix_len;
        assert!(same(&rt.instances[s0..], &prev_same[s0..]));
    }
}

#[test]
fn runtime_mid_stream_edit_certifies_unchanged_prefix_and_suffix_and_clears_suffix_on_len_change() {
    struct MidEditScene {
        mid_accent: Color,
        mid_text: LiveText,
    }
    fn view(s: &MidEditScene, _: &mut Cx<MidEditScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let mid = row()
            .key("mid_card")
            .w_full()
            .h(20.0)
            .fill(s.mid_accent)
            .child(
                text("seed")
                    .key("mid_text")
                    .size(200.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.mid_text),
            );
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.10))
            .child(static_rows("head", 48))
            .child(mid)
            .child(static_rows("tail", 48))
    }

    let dt = 1.0 / 60.0;
    for copies_mode in [false, true] {
        let mut rt = Runtime::new(
            MidEditScene {
                mid_accent: rgb(0.16, 0.18, 0.26),
                mid_text: LiveText::new("v0"),
            },
            view,
            (320.0, 680.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(copies_mode);
        rt.frame(0.0);

        // 1. Same-length mid-stream edit certifies BOTH prefix (>= 2 * BLOCK) and suffix (>= 2 * BLOCK).
        let prev = rt.instances.clone();
        rt.update(|s, tx| {
            s.mid_accent = rgb(0.85, 0.30, 0.25);
            tx.instant();
        });
        rt.frame(dt);
        let p = rt.upload_prefix_proof().expect("mid-stream same-len proof");
        assert!(p.prefix_len >= 2 * BLOCK, "prefix={}", p.prefix_len);
        assert!(p.suffix_len >= 2 * BLOCK, "suffix={}", p.suffix_len);
        assert!(same(&rt.instances[..p.prefix_len], &prev[..p.prefix_len]));
        let s0 = rt.instances.len() - p.suffix_len;
        assert!(same(&rt.instances[s0..], &prev[s0..]));

        // 2. Length-changing mid-stream edit keeps prefix_len >= 2 * BLOCK and clears suffix_len == 0.
        let prev_grow = rt.instances.clone();
        rt.state
            .mid_text
            .set("v1 longer text changes instance count");
        rt.frame(dt);
        let p_grow = rt.upload_prefix_proof().expect("mid-stream grow proof");
        assert!(p_grow.prefix_len >= 2 * BLOCK);
        assert_eq!(
            p_grow.suffix_len, 0,
            "length change must fail closed suffix_len == 0"
        );
        assert!(same(
            &rt.instances[..p_grow.prefix_len],
            &prev_grow[..p_grow.prefix_len]
        ));
    }
}

#[test]
fn subtree_rejects_has_outline_glyph_landing_to_still_and_non_zero_capture_slot() {
    struct SimpleScene {
        tail: LiveText,
    }
    fn view(s: &SimpleScene, _: &mut Cx<SimpleScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.10))
            .child(static_rows("lead", 12))
            .child(
                text("seed")
                    .key("tail")
                    .size(200.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.tail),
            )
    }

    let scene = SimpleScene {
        tail: LiveText::new("v0"),
    };
    let mut rt = Runtime::new(scene, view, (320.0, 320.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    rt.state.tail.set("v1"); rt.core_mut().paint.fast.or_insert().clear_idle_stamp();
    rt.frame(1.0 / 60.0);

    let list_idx = rt
        .core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some("lead_list"))
        .unwrap();
    let max_inst = rt.instances.len();

    let kept = |r: &Runtime<SimpleScene>| {
        r.core()
            .subtree_is_unshifted_keep_copy(list_idx, list_idx as u32, max_inst)
    };
    assert!(kept(&rt));

    // 1. `Landing -> Still`: `HAS_OUTLINE_GLYPH` present on prev only (or both while still).
    rt.core_mut().paint.keep.or_insert().prev_shift[list_idx].flags |= super::shift::HAS_OUTLINE_GLYPH;
    assert!(!kept(&rt));
    rt.core_mut().paint.keep.or_insert().shift[list_idx].flags |= super::shift::HAS_OUTLINE_GLYPH;
    assert!(!kept(&rt));
    rt.core_mut().paint.keep.or_insert().prev_shift[list_idx].flags &= !super::shift::HAS_OUTLINE_GLYPH;
    rt.core_mut().paint.keep.or_insert().shift[list_idx].flags &= !super::shift::HAS_OUTLINE_GLYPH;
    assert!(kept(&rt));

    // 2. Cleared `REC_FLAG_KEPT_COPY` and non-zero `capture_slot` must both reject.
    rt.core_mut().paint.keep.or_insert().recs[list_idx].set_kept_copy(false);
    assert!(!kept(&rt));
    rt.core_mut().paint.keep.or_insert().recs[list_idx].set_kept_copy(true);
    rt.core_mut().paint.keep.or_insert().recs[list_idx].set_capture_slot(1);
    assert!(!kept(&rt));
    rt.core_mut().paint.keep.or_insert().recs[list_idx].set_capture_slot(0);
    rt.core_mut().paint.keep.or_insert().prev[list_idx].set_capture_slot(1);
    assert!(!kept(&rt));
}

#[test]
fn empty_patched_loop_tick_replaces_stale_proof_and_hold_promote_requires_flag() {
    struct HoldScene {
        passive_rev: Rc<Cell<u64>>,
        tail: LiveText,
    }
    fn view(s: &HoldScene, _: &mut Cx<HoldScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let rev = Rc::clone(&s.passive_rev);
        let rev_c = Rc::clone(&s.passive_rev);
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.10))
            .child(static_rows("lead", 48))
            .child(
                el().key("chart")
                    .size(160.0, 16.0)
                    .shape_with_rev(rev, move |[w, h], _, sh| {
                        bar_shape(rev_c.get() as u32, 3, w, h, sh)
                    }),
            )
            .child(
                text("seed")
                    .key("tail")
                    .size(200.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.tail),
            )
    }

    let dt = 1.0 / 60.0;
    let rev = Rc::new(Cell::new(0u64));
    let scene = HoldScene {
        passive_rev: Rc::clone(&rev),
        tail: LiveText::new("v0"),
    };
    let mut rt = Runtime::new(scene, view, (320.0, 480.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    let p0 = rt.upload_prefix_proof().expect("seed proof");

    // 1. Empty `patched` loop tick keeps `active_stream_gen` intact while replacing any prior
    //    `last_proof` with a zero-edge identity proof so a rendered no-op never exposes stale data.
    rt.state.tail.set("v1");
    rt.frame(dt);
    let p1 = rt.upload_prefix_proof().expect("frame 1 proof");
    assert_eq!(p1.base_stream_gen, p0.next_stream_gen);
    assert!(p1.prefix_len >= 2 * BLOCK);
    rt.core_mut().note_upload_prefix_loop_patch(&[]);
    let id = rt.upload_prefix_proof().expect("empty loop identity proof");
    assert_eq!(
        (
            id.base_stream_gen,
            id.next_stream_gen,
            id.prefix_len,
            id.suffix_len
        ),
        (p1.next_stream_gen, p1.next_stream_gen, 0, 0)
    );
    let hold_frame = |r: &Runtime<HoldScene>| r.core().paint.fast.or_init().upload_prefix.hold_build_frame;
    let hold_step = |r: &mut Runtime<HoldScene>, msg: &str| {
        r.state.tail.set(msg);
        crate::runtime::RuntimeCore::with_passive_shape_mode_in(
            r,
            Runtime::core_mut,
            crate::el::PassiveShapeMode::Hold,
            |r| {
                r.frame(dt);
            },
        );
    };
    assert_eq!(hold_frame(&rt), None);

    // 2. Hold build WITHOUT a dirty passive shape must NOT arm `hold_build_frame`.
    hold_step(&mut rt, "v2 hold clean passive");
    assert_eq!(hold_frame(&rt), None);

    // 3. Hold build WITH dirty passive arms `hold_build_frame`; `allow_promote_hold == false`
    //    chains off the Hold build's active gen instead of promoting its prior baseline.
    rev.set(1);
    hold_step(&mut rt, "v3 hold dirty passive");
    let p_hold = rt.upload_prefix_proof().expect("hold build proof");
    assert_eq!(hold_frame(&rt), Some(rt.core().paint.keep.or_init().frame));
    let (pre_paint, pre_len) = (rt.core().paint_count(), rt.instances.len());
    rt.core_mut().finish_upload_prefix_splice(
        (pre_paint, pre_len),
        (p_hold.prefix_len, pre_len),
        false,
        false,
        false,
    );
    let p_no_prom = rt
        .upload_prefix_proof()
        .expect("non-promoting splice proof");
    assert_eq!(p_no_prom.base_stream_gen, p_hold.next_stream_gen);
    assert_eq!(hold_frame(&rt), None);

    // 4. Quiet passive splice (`allow_promote_hold == true`) promotes a same-frame Hold build.
    hold_step(&mut rt, "v4 hold promote");
    let p_hold2 = rt.upload_prefix_proof().expect("hold build #2 proof");
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt.core().paint.fast.or_init().last_repaint_spliced);
    let p_prom = rt.upload_prefix_proof().expect("promoted splice proof");
    assert_eq!(p_prom.base_stream_gen, p_hold2.base_stream_gen);
    assert!(p_prom.prefix_len >= 2 * BLOCK);
    assert_eq!(hold_frame(&rt), None);
}
