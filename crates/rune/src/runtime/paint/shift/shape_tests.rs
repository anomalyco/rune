//! Regression tests for `PaintKeep` shift reuse, `loop_step` scroll fast path, and retained
//! fallback slice replay on `canvas_with` and vector shapes across fractional scroll offsets.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;

use super::tests::assert_matches_fresh;
use super::*;
use crate::render::{KIND_RADIAL, KIND_RECT, KIND_SEGMENT, KIND_TRIANGLE};
use crate::shape::Gradient;
use crate::{
    Color, Cx, El, Env, FontSmoothing, GrowthSpec, LineCap, LiveRev, Runtime, ScrollSpec, Shape,
    TextStyle, WheelEvent, canvas_with, col, el, row, text,
};

fn rgb(r: f32, g: f32, b: f32) -> Color { Color { r, g, b, a: 1.0 } }
fn whole(v: f32) -> bool { (v - v.round()).abs() < 1e-4 }

fn node_idx_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing node key {key:?}"))
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..24 { if !rt.frame(1.0 / 120.0) { break; } }
}

fn step_trio<S: 'static>(strict: &mut Runtime<S>, copy: &mut Runtime<S>, fresh: &mut Runtime<S>, x: f32, y: f32, delta: f32) {
    for r in [&mut *strict, &mut *copy, &mut *fresh] { r.wheel(x, y, delta); }
    strict.frame(1.0 / 120.0);
    copy.frame(1.0 / 120.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 120.0);
}

#[test]
fn canvas_with_vector_thumbnails_reuse_paint_keep_across_fractional_scroll_and_match_fresh() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct State {
        calls: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let calls = Rc::clone(&s.calls);
        col()
            .key("scroll")
            .size(240.0, 220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..24).map(move |i| {
                let calls = Rc::clone(&calls);
                let thumb = canvas_with(move |size, _scale| {
                    calls.set(calls.get() + 1);
                    let [w, h] = size;
                    let phase = (i % 5) as f32 * 1.5;
                    Shape::new()
                        .fill(
                            vec![[2.0, h - 2.0], [w * 0.5, 2.0 + phase], [w - 2.0, h - 2.0]],
                            rgb(0.3, 0.7, 0.9),
                        )
                        .line(
                            [2.0, h * 0.5],
                            [w - 2.0, 3.0 + phase],
                            1.5,
                            LineCap::Round,
                            Color::WHITE,
                        )
                })
                .key(format!("thumb-{i}"))
                .size(28.0, 24.0);
                row()
                    .key(format!("row-{i}"))
                    .w_full()
                    .h(36.0)
                    .px(8.0)
                    .gap(8.0)
                    .child(thumb)
            }))
    }

    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let (strict_calls, copy_calls, fresh_calls) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let mut strict = Runtime::new(State { calls: Rc::clone(&strict_calls) }, view, (240.0, 220.0), Env::new(true, scale));
        strict.set_paint_keep_strict(true);
        let mut copy = Runtime::new(State { calls: Rc::clone(&copy_calls) }, view, (240.0, 220.0), Env::new(true, scale));
        let mut fresh = Runtime::new(State { calls: Rc::clone(&fresh_calls) }, view, (240.0, 220.0), Env::new(true, scale));
        for r in [&mut strict, &mut copy, &mut fresh] { r.set_system_reduced_motion(false); r.set_font_smoothing(FontSmoothing::WindfoilChromium); r.frame(0.0); }
        copy.paint.keep.or_insert().force_copy = true;

        let thumb_idx = node_idx_by_key(&copy, "thumb-2");
        assert_eq!(copy.paint.keep.or_init().shift[thumb_idx].flags & HAS_UNBOXED_SHAPE, 0, "scale={scale}: pure vector canvas_with must not be HAS_UNBOXED_SHAPE");
        assert!(copy.instances.iter().any(|q| q.params[1] == KIND_SEGMENT) && copy.instances.iter().any(|q| q.params[1] == KIND_TRIANGLE));

        let (mut max_kept, mut saw_fractional_segment, mut calls_after_warmup) = (0usize, false, None);
        for step in 0..14 {
            // 0.37 pt/frame produces fractional pixel scroll offsets on every scale.
            step_trio(&mut strict, &mut copy, &mut fresh, 120.0, 110.0, -0.37);

            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}: strict PaintKeep mismatch");
            assert_matches_fresh(&mut copy, &mut fresh, &format!("canvas_with scale={scale} step={step}"));
            if copy.instances.iter().any(|q| q.params[1] == KIND_SEGMENT && !whole(q.radii[1])) {
                saw_fractional_segment = true;
                max_kept = max_kept.max(copy.paint.keep.or_init().last_kept);
            }
            if step == 4 { calls_after_warmup = Some(copy_calls.get()); }
        }
        assert!(saw_fractional_segment, "scale={scale}: test must exercise fractional segment coords");
        assert!(max_kept > 0, "scale={scale}: canvas_with thumbnails must hit PaintKeep shift copy");
        let warmup = calls_after_warmup.unwrap();
        assert!(copy_calls.get() <= warmup + 4, "scale={scale}: closure calls grew during shift reuse (warmup={warmup}, end={})", copy_calls.get());
    }
}

#[test]
fn canvas_with_view_box_rect_and_radial_gradient_glide_and_reuse_paint_keep_on_fractional_scroll() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(240.0, 220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..20).map(|i| {
                let thumb = canvas_with(move |_size, _scale| {
                    let grad = Gradient::radial(
                        [12.3, 10.7],
                        10.0,
                        [(0.0, rgb(1.0, 0.8, 0.2)), (1.0, rgb(0.2, 0.3, 0.8))],
                    );
                    Shape::new()
                        .view_box(24.0, 24.0)
                        .rect([2.25, 3.25, 16.0, 12.0], rgb(0.9, 0.4, 0.2))
                        .rect_gradient([4.0, 6.0, 14.0, 10.0], grad)
                        .fill(vec![[2.0, 22.0], [12.0, 4.0], [22.0, 22.0]], rgb(0.2, 0.8, 0.4))
                })
                .key(format!("vb-{i}"))
                .size(24.0, 24.0);
                row().key(format!("row-{i}")).w_full().h(36.0).px(8.0).child(thumb)
            }))
    }

    for scale in [1.0f32, 1.5, 2.0] {
        let mut strict = Runtime::new((), view, (240.0, 220.0), Env::new(true, scale));
        strict.set_paint_keep_strict(true);
        let mut copy = Runtime::new((), view, (240.0, 220.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (240.0, 220.0), Env::new(true, scale));
        for r in [&mut strict, &mut copy, &mut fresh] { r.set_system_reduced_motion(false); r.set_font_smoothing(FontSmoothing::WindfoilChromium); r.frame(0.0); }
        copy.paint.keep.or_insert().force_copy = true;

        let vb_idx = node_idx_by_key(&copy, "vb-2");
        assert_eq!(copy.paint.keep.or_init().shift[vb_idx].flags & HAS_UNBOXED_SHAPE, 0, "scale={scale}: view_box canvas_with must not be HAS_UNBOXED_SHAPE");
        assert!(copy.instances.iter().any(|q| q.params[1] == KIND_RECT));
        assert!(copy.instances.iter().any(|q| q.params[1] == KIND_RADIAL));
        assert!(copy.instances.iter().any(|q| q.params[1] == KIND_TRIANGLE));

        let (mut max_kept, mut saw_frac_rect) = (0usize, false);
        for step in 0..14 {
            step_trio(&mut strict, &mut copy, &mut fresh, 120.0, 110.0, -0.37);
            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}");
            assert_matches_fresh(&mut copy, &mut fresh, &format!("view_box scale={scale} step={step}"));
            if copy.instances.iter().any(|q| q.params[1] == KIND_RECT && !whole(q.rect[1])) {
                saw_frac_rect = true;
                max_kept = max_kept.max(copy.paint.keep.or_init().last_kept);
            }
        }
        assert!(saw_frac_rect, "scale={scale}: view_box Op::Rect must glide smoothly at fractional coordinates with RigidGlide");
        assert!(max_kept > 0, "scale={scale}: view_box canvas_with must hit PaintKeep shift copy on fractional scroll");
    }
}

#[test]
fn view_box_sub_quantum_rect_is_preserved_and_matches_fresh_across_fractional_scroll() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    const TINY_W: f32 = 1.0 / 256.0;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(200.0, 180.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..16).map(|i| {
                let hairline = canvas_with(|_, _| {
                    Shape::new()
                        .view_box(24.0, 24.0)
                        .rect([0.0, 0.0, TINY_W, 10.0], Color::WHITE)
                })
                .key(format!("tiny-{i}"))
                .size(24.0, 24.0);
                row().key(format!("row-{i}")).w_full().h(32.0).px(8.0).child(hairline)
            }))
    }

    for scale in [1.0f32, 1.5, 2.0] {
        let mut strict = Runtime::new((), view, (200.0, 180.0), Env::new(true, scale));
        strict.set_paint_keep_strict(true);
        let mut copy = Runtime::new((), view, (200.0, 180.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (200.0, 180.0), Env::new(true, scale));
        for r in [&mut strict, &mut copy, &mut fresh] { r.set_system_reduced_motion(false); r.frame(0.0); }
        copy.paint.keep.or_insert().force_copy = true;

        let expected_w = TINY_W * scale;
        let has_tiny = |rt: &Runtime<()>| {
            rt.instances.iter().any(|q| q.params[1] == KIND_RECT && q.rect[2] > 0.0 && (q.rect[2] - expected_w).abs() < 1e-5)
        };
        assert!(has_tiny(&copy), "scale={scale}: sub-1/64 view_box rect must never collapse to zero");
        let tiny_idx = node_idx_by_key(&copy, "tiny-1");
        assert_ne!(copy.paint.keep.or_init().shift[tiny_idx].flags & HAS_UNBOXED_SHAPE, 0, "scale={scale}: sub-1/64 off-grid view_box rect must fail closed");

        for step in 0..8 {
            step_trio(&mut strict, &mut copy, &mut fresh, 100.0, 90.0, -0.37);
            assert!(has_tiny(&copy), "scale={scale} step={step}: sub-1/64 rect dropped under scroll");
            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}");
            assert_matches_fresh(&mut copy, &mut fresh, &format!("tiny-vb scale={scale} step={step}"));
        }
    }
}

#[test]
fn expanded_stroke_coincident_world_grid_width_2_000012_fails_closed_at_160_144_under_dy_neg_32_5() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let content = el().key("content").size(240.0, 480.0).child(
            canvas_with(|_, _| {
                // Translucent multi-segment stroke expands to local vertex offset +/- 1.000006 px.
                // At world y = 144.0 (ULP = 2^-16), 144.0 + 1.000006 rounds to exact 145.0 on the
                // 1/64 grid, but under dy = -32.5 (y = 111.5, ULP = 2^-17) fresh paint produces
                // 112.5000076 instead of 112.5. Local-space classification must fail closed.
                Shape::new().stroke(
                    vec![[0.0, 0.0], [16.0, 0.0], [16.0, 16.0]],
                    2.000012,
                    Color::WHITE.alpha(0.5),
                )
            })
            .key("coinc-stroke")
            .absolute(160.0, 144.0)
            .size(40.0, 40.0),
        );
        col()
            .key("scroll")
            .size(240.0, 240.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(content)
    }

    let mut strict = Runtime::new((), view, (240.0, 240.0), Env::new(true, 1.0));
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new((), view, (240.0, 240.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), view, (240.0, 240.0), Env::new(true, 1.0));
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.set_system_reduced_motion(false);
        r.frame(0.0);
    }
    copy.paint.keep.or_insert().force_copy = true;

    let stroke_idx = node_idx_by_key(&copy, "coinc-stroke");
    assert_ne!(
        copy.paint.keep.or_init().shift[stroke_idx].flags & HAS_UNBOXED_SHAPE,
        0,
        "expanded stroke with width=2.000012 at (160, 144) must be flagged HAS_UNBOXED_SHAPE from local ops"
    );

    // Jump to scroll y = 32.5 (dy = -32.5) and continue fractional scrolling.
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update(|_, tx| tx.scroll_to_instant_f64("scroll", 0.0, 32.5));
    }
    strict.frame(1.0 / 120.0);
    copy.frame(1.0 / 120.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 120.0);
    assert_eq!(strict.paint_keep_mismatches(), 0, "dy=-32.5 strict mismatch");
    assert_matches_fresh(&mut copy, &mut fresh, "coincident expanded stroke dy=-32.5");

    for step in 0..6 {
        step_trio(&mut strict, &mut copy, &mut fresh, 120.0, 120.0, -0.5);
        assert_eq!(strict.paint_keep_mismatches(), 0, "step={step} strict mismatch");
        assert_matches_fresh(&mut copy, &mut fresh, &format!("coincident expanded stroke step={step}"));
    }
}

#[test]
fn unboxed_rect_shape_and_expanded_stroke_fail_closed_on_fractional_scroll_with_strict_parity() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                200,
                40.0,
                |_: &(), i| format!("r{i}").into(),
                |_: &(), i| {
                    let item = if i % 2 == 0 {
                        // Unboxed `Op::Rect` snaps from `f32` `origin_pt` via `grid(v, s)`: must fail closed.
                        canvas_with(|_, _| Shape::new().rect([1.25, 2.25, 16.0, 10.0], Color::WHITE))
                            .key(format!("unboxed-rect-{i}"))
                            .size(24.0, 20.0)
                    } else {
                        // Translucent multi-segment stroke expands to unquantized vertices: must fail closed.
                        canvas_with(|_, _| {
                            Shape::new().stroke(
                                vec![[2.0, 18.0], [12.0, 3.0], [22.0, 18.0]],
                                2.0,
                                Color::WHITE.alpha(0.5),
                            )
                        })
                        .key(format!("expanded-stroke-{i}"))
                        .size(24.0, 20.0)
                    };
                    row()
                        .w_full()
                        .h(40.0)
                        .px(8.0)
                        .gap(8.0)
                        .child(item)
                        .child(text(format!("row {i}")).font(TextStyle::new(11.0, 400.0)))
                },
            );
        col().w_full().h_full().child(
            col()
                .key("scroll")
                .w_full()
                .h(240.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    for scale in [1.1f32, 1.5] {
        let mut strict = Runtime::new((), view, (260.0, 240.0), Env::new(true, scale));
        strict.set_paint_keep_strict(true);
        let mut copy = Runtime::new((), view, (260.0, 240.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (260.0, 240.0), Env::new(true, scale));
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.set_system_reduced_motion(false);
            settle(r);
        }
        copy.paint.keep.or_insert().force_copy = true;

        let rect_idx = node_idx_by_key(&copy, "unboxed-rect-2");
        let stroke_idx = node_idx_by_key(&copy, "expanded-stroke-3");
        assert_ne!(copy.paint.keep.or_init().shift[rect_idx].flags & HAS_UNBOXED_SHAPE, 0, "scale={scale}: unboxed Op::Rect must stay HAS_UNBOXED_SHAPE");
        assert_ne!(copy.paint.keep.or_init().shift[stroke_idx].flags & HAS_UNBOXED_SHAPE, 0, "scale={scale}: expanded stroke must stay HAS_UNBOXED_SHAPE");

        for r in [&mut strict, &mut copy, &mut fresh] { r.update(|_, tx| tx.scroll_to_instant_f64("scroll", 0.0, 4_200.0)); }
        strict.frame(1.0 / 120.0);
        copy.frame(1.0 / 120.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 120.0);
        assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale}: jump strict mismatch");
        assert_matches_fresh(&mut copy, &mut fresh, &format!("fail-closed jump scale={scale}"));

        for step in 0..10 {
            step_trio(&mut strict, &mut copy, &mut fresh, 130.0, 120.0, -0.45);
            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}");
            assert_matches_fresh(&mut copy, &mut fresh, &format!("fail-closed scale={scale} step={step}"));
        }
    }
}

#[test]
fn canvas_with_vector_thumbnails_hit_loop_step_scroll_fast_path_on_fractional_glide() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    const DT: f64 = 1.0 / 120.0;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let thumb = |i: usize| {
            canvas_with(move |size, _scale| {
                let [w, h] = size;
                let offset = (i % 3) as f32 * 2.0;
                Shape::new()
                    .fill(
                        vec![[2.0, h - 2.0], [w * 0.5, 2.0 + offset], [w - 2.0, h - 2.0]],
                        rgb(0.4, 0.7, 1.0),
                    )
                    .line([2.0, h * 0.5], [w - 2.0, h * 0.5], 1.5, LineCap::Round, Color::WHITE)
            })
            .size(28.0, 24.0)
        };
        let list = col()
            .w_full()
            .pt(80.0)
            .gap(12.0)
            .child(row().size(240.0, 32.0).px(8.0).child(thumb(0)))
            .child(row().size(240.0, 32.0).px(8.0).child(thumb(1)))
            .child(row().size(240.0, 32.0).px(8.0).child(thumb(2)))
            .child(el().size(10.0, 260.0))
            .child(row().size(240.0, 32.0).px(8.0).child(thumb(3)))
            .child(row().size(240.0, 32.0).px(8.0).child(thumb(4)));
        col().size(320.0, 360.0).child(
            col()
                .key("vp")
                .size(280.0, 320.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    for scale in [1.0f32, 1.5] {
        let mut checked = Runtime::new((), view, (320.0, 360.0), Env::new(true, scale));
        checked.set_system_reduced_motion(false);
        checked.set_font_smoothing(FontSmoothing::WindfoilChromium);
        checked.frame(0.0);
        checked.update(|_, tx| tx.scroll_to("vp", 0.0, 36.0));
        checked.frame(DT);

        let mut checked_hits = 0usize;
        let mut saw_frac_hit = false;
        for step in 0..30 {
            let res = checked.core_mut().loop_step_checked(DT);
            checked.frame(DT);
            if res == Err("checked against an ordinary frame") {
                assert_eq!(
                    checked.core_mut().loop_checked(),
                    Some((0, 0.0)),
                    "scale={scale} step={step}: loop_step scroll prediction must match fresh paint bit-exact"
                );
                checked_hits += 1;
                if checked
                    .instances
                    .iter()
                    .any(|q| q.params[1] == KIND_SEGMENT && !whole(q.radii[1]))
                {
                    saw_frac_hit = true;
                }
            }
        }
        assert!(
            checked_hits >= 5,
            "scale={scale}: canvas_with vector thumbnails must hit loop_step scroll fast path (got {checked_hits})"
        );
        assert!(
            saw_frac_hit,
            "scale={scale}: loop_step scroll hits must include fractional segment coordinates"
        );
        assert_eq!(checked.paint_keep_mismatches(), 0);
    }
}

#[test]
fn row_with_unboxed_shape_leaf_and_clean_siblings_shift_reuses_siblings_under_has_scroll_err() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                400,
                48.0,
                |_: &(), i| format!("msg-{i}").into(),
                |_: &(), i| {
                    let shape_leaf = canvas_with(|_, _| {
                        Shape::new().rect([1.25, 2.25, 16.0, 12.0], Color::WHITE)
                    })
                    .key(format!("unboxed-leaf-{i}"))
                    .size(24.0, 20.0);
                    let clean_body = col()
                        .key(format!("clean-body-{i}"))
                        .size(160.0, 38.0)
                        .gap(4.0)
                        .border(1.0, Color::WHITE.alpha(0.3))
                        .child(
                            text(format!("Message paragraph #{i}"))
                                .key(format!("clean-para-{i}"))
                                .font(TextStyle::new(11.0, 400.0))
                                .color(Color::WHITE),
                        )
                        .child(
                            el().key(format!("clean-badge-{i}"))
                                .size(64.0, 12.0)
                                .fill(rgb(0.25, 0.45, 0.75)),
                        );
                    row()
                        .w_full()
                        .h(48.0)
                        .px(8.0)
                        .gap(8.0)
                        .child(shape_leaf)
                        .child(clean_body)
                },
            );
        col().w_full().h_full().child(
            col()
                .key("scroll")
                .w_full()
                .h(240.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let scale = 1.25_f32;
    let mut strict = Runtime::new((), view, (260.0, 240.0), Env::new(true, scale));
    strict.set_paint_keep_strict(true);
    let mut copy = Runtime::new((), view, (260.0, 240.0), Env::new(true, scale));
    let mut fresh = Runtime::new((), view, (260.0, 240.0), Env::new(true, scale));
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.set_system_reduced_motion(false);
        r.set_wheel_glide(false);
        settle(r);
        // Jump to 10,000.2 pt (12,500.25 px at 1.25x) so non-zero `scroll_dy_err` engages `has_scroll_err && recompute_drawn_y`.
        r.update(|_, tx| tx.scroll_to_instant_f64("scroll", 0.0, 10_000.2));
        settle(r);
    }
    copy.paint.keep.or_insert().force_copy = true;

    // Scroll by an exact integer physical-pixel step (-16.0 pt @ 1.25x = -20.0 px) under
    // `has_scroll_err && recompute_drawn_y`: ancestor rows descend along the spine to repaint
    // `unboxed-leaf-*` fresh while clean sibling subtrees (`clean-body-*`) shift-copy!
    let mut saw_sibling_shift = false;
    for step in 0..4 {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.wheel_event(WheelEvent::new(0.0, -16.0).at(130.0, 120.0).notch(true));
        }
        strict.frame(1.0 / 120.0);
        copy.frame(1.0 / 120.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 120.0);
        let vp_idx = strict
            .tree
            .find_slot(|n| n.key.as_deref() == Some("scroll"))
            .unwrap();
        assert_eq!(
            strict.paint.keep.or_init().recorded_unboxed_shape(vp_idx, strict.tree.nodes_gen()),
            Some(true),
            "step={step}: scroll viewport must retain HAS_UNBOXED_SHAPE in PaintKeep shift flags"
        );
        assert_eq!(strict.paint_keep_mismatches(), 0, "step={step}: strict mismatch");
        assert_matches_fresh(&mut copy, &mut fresh, &format!("unboxed-siblings step={step}"));
        if copy.paint.keep.or_init().last_kept > 0 {
            saw_sibling_shift = true;
        }
        #[cfg(debug_assertions)]
        {
            let shifted_plan = strict.tree.walk_nodes().find_map(|(idx, n)| {
                n.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("clean-body-"))
                    .then(|| strict.paint.keep.or_init().verify_shift[idx])
                    .flatten()
                    .filter(|p| p.mode == ShiftMode::Visible)
            });
            let plan = shifted_plan.unwrap_or_else(|| {
                panic!("step={step}: clean sibling subtree must shift-copy while unboxed shape leaf paints fresh")
            });
            assert!(
                plan.has_scroll_err && plan.recompute_drawn_y,
                "step={step}: test must exercise compensated has_scroll_err && recompute_drawn_y path"
            );
            let any_leaf_shifted = strict.tree.walk_nodes().any(|(idx, n)| {
                n.key.as_deref().is_some_and(|k| k.starts_with("unboxed-leaf-"))
                    && strict.paint.keep.or_init().verify_shift[idx]
                        .is_some_and(|p| p.mode == ShiftMode::Visible)
            });
            assert!(
                !any_leaf_shifted,
                "step={step}: unboxed shape leaf itself must never shift-copy under has_scroll_err"
            );
        }
    }
    assert!(
        saw_sibling_shift,
        "clean siblings inside a row containing an unshiftable shape must shift-copy under has_scroll_err"
    );
}

#[test]
fn cold_generation_rebuild_introducing_unboxed_shape_blocks_auto_pose_immediately() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    #[derive(Default)]
    struct S {
        show_unboxed: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let show = s.show_unboxed;
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                200,
                40.0,
                |_: &S, i| format!("row-{i}").into(),
                move |_: &S, i| {
                    let mut r = row().w_full().h(40.0).px(8.0).gap(8.0).child(
                        text(format!("Row #{i}"))
                            .font(TextStyle::new(12.0, 400.0))
                            .color(Color::WHITE),
                    );
                    if show {
                        r = r.child(
                            canvas_with(|_, _| {
                                Shape::new().rect([1.25, 2.25, 14.0, 10.0], Color::WHITE)
                            })
                            .key(format!("cold-unboxed-{i}"))
                            .size(20.0, 16.0),
                        );
                    }
                    r
                },
            );
        col().w_full().h_full().child(
            col()
                .key("scroll")
                .w_full()
                .h(240.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (260.0, 240.0), Env::new(true, 1.25));
    rt.set_paint_keep_strict(true);
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(false);
    settle(&mut rt);

    // Rebuild to introduce an unboxed `canvas_with` during active wheel scrolling: before shift
    // flags exist for the new `nodes_gen`, the cold-generation fallback must keep auto-pose off.
    rt.update(|s, tx| {
        tx.instant();
        s.show_unboxed = true;
    });
    rt.wheel_event(WheelEvent::new(0.0, -16.0).at(130.0, 120.0).notch(true));
    rt.frame(1.0 / 120.0);
    let vp_idx = rt
        .tree
        .find_slot(|n| n.key.as_deref() == Some("scroll"))
        .unwrap();
    assert_eq!(
        rt.paint.keep.or_init().recorded_unboxed_shape(vp_idx, rt.tree.nodes_gen()),
        Some(true),
        "first paint after rebuild must record HAS_UNBOXED_SHAPE for the new nodes_gen"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn hidden_shape_slots_under_rounded_clip_scroll_without_paint_keep_mismatch() {
    struct State {
        rev: LiveRev,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rev = s.rev.clone();
        col()
            .size(240.0, 260.0)
            .child(el().key("header").size(240.0, 24.0).fill(rgb(0.12, 0.14, 0.18)))
            .child(
                col()
                    .key("vp")
                    .size(240.0, 236.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..20).map(move |i| {
                        let rev = rev.clone();
                        row()
                            .key(format!("card-{i}"))
                            .size(220.0, 36.0)
                            .radius(8.0)
                            .clip_rounded(8.0)
                            .fill(rgb(0.18, 0.22, 0.28))
                            .child(
                                el().key(format!("shape-{i}"))
                                    .size(160.0, 20.0)
                                    .shape_with_live(&rev, |[w, h], _, sh| {
                                        sh.with_fixed_arity()
                                            .line(
                                                [2.0, h * 0.5],
                                                [w - 2.0, h * 0.5],
                                                2.0,
                                                LineCap::Round,
                                                rgb(0.3, 0.7, 0.9),
                                            )
                                            .hidden()
                                            .hidden()
                                            .rect([0.0, 0.0, 8.0, 8.0], Color::TRANSPARENT)
                                    }),
                            )
                    })),
            )
    }

    let is_hidden = |q: &Instance| {
        q.kind() == Some(crate::render::Kind::Rect)
            && q.rect[2] == 0.0
            && q.rect[3] == 0.0
            && q.fill[3] == 0.0
    };

    for spatial in [false, true] {
        let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(spatial);
        for scale in [1.0f32, 2.0] {
            let mut strict = Runtime::new(State { rev: LiveRev::new() }, view, (240.0, 260.0), Env::new(true, scale));
            strict.set_paint_keep_strict(true);
            let mut copy = Runtime::new(State { rev: LiveRev::new() }, view, (240.0, 260.0), Env::new(true, scale));
            let mut fresh = Runtime::new(State { rev: LiveRev::new() }, view, (240.0, 260.0), Env::new(true, scale));
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.set_system_reduced_motion(false);
                r.set_wheel_glide(false);
                settle(r);
            }
            copy.set_paint_keep_copies(true);

            let initial_hidden = copy.instances.iter().filter(|q| is_hidden(q)).count();
            assert!(initial_hidden >= 3, "spatial={spatial} scale={scale}: expected hidden shape slots");

            let card_idx = node_idx_by_key(&copy, "card-2");
            assert_ne!(
                copy.paint.keep.or_init().shift[card_idx].flags & INNER_CLIP,
                0,
                "spatial={spatial} scale={scale}: clip_rounded card must carry INNER_CLIP"
            );

            let mut saw_inner_clip_shift = false;
            let mut saw_copy = false;
            let deltas = [-8.0f32, -8.0, -8.0, -12.0, -16.0, -8.0, 8.0, 8.0, 12.0, -8.0];
            for (step, &dy) in deltas.iter().enumerate() {
                step_trio(&mut strict, &mut copy, &mut fresh, 120.0, 140.0, dy);
                assert_eq!(
                    strict.paint_keep_mismatches(),
                    0,
                    "spatial={spatial} scale={scale} step={step}: strict PaintKeep mismatch"
                );
                assert_matches_fresh(
                    &mut copy,
                    &mut fresh,
                    &format!("hidden shape clip_rounded spatial={spatial} scale={scale} step={step}"),
                );
                for q in copy.instances.iter().filter(|q| is_hidden(q)) {
                    assert_eq!(q.clip, [0.0; 4], "spatial={spatial} scale={scale} step={step}: hidden clip shifted");
                    assert_eq!(q.pixel_bounds(1024, 1024), [0; 4]);
                }
                if strict.paint.keep.or_init().verify_shift.iter().any(|p| {
                    p.is_some_and(|pl| (pl.flags & INNER_CLIP) != 0 && pl.shift_y != 0.0)
                }) {
                    saw_inner_clip_shift = true;
                }
                if copy.paint.keep.or_init().last_kept > 0 {
                    saw_copy = true;
                }
            }
            if !spatial {
                assert!(saw_inner_clip_shift, "scale={scale}: test must exercise INNER_CLIP scroll shift");
                assert!(saw_copy, "scale={scale}: test must exercise PaintKeep shift copy");
            }
        }
    }
}
