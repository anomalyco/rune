//! Regression tests for `PaintKeep` shift reuse, `loop_step` scroll fast path, and retained
//! fallback slice replay on `canvas_with` and vector shapes across fractional scroll offsets.

use std::cell::Cell;
use std::rc::Rc;

use super::tests::assert_matches_fresh;
use super::*;
use crate::present::{LayerTraits, RetainedLayerId, RetainedLayerSpec};
use crate::render::{KIND_RADIAL, KIND_RECT, KIND_SEGMENT, KIND_TRIANGLE};
use crate::shape::Gradient;
use crate::{
    Color, Cx, El, Env, GrowthSpec, LineCap, Runtime, ScrollSpec, Shape, TextStyle, canvas,
    canvas_with, col, el, row, text,
};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn node_idx_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node key {key:?}"))
}

fn whole(v: f32) -> bool {
    (v - v.round()).abs() < 1e-4
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..8 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
}

#[test]
fn canvas_with_vector_thumbnails_reuse_paint_keep_across_fractional_scroll_and_match_fresh() {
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
        let strict_calls = Rc::new(Cell::new(0));
        let copy_calls = Rc::new(Cell::new(0));
        let fresh_calls = Rc::new(Cell::new(0));
        let mut strict = Runtime::new(
            State { calls: Rc::clone(&strict_calls) },
            view,
            (240.0, 220.0),
            Env::new(true, scale),
        );
        strict.set_paint_keep_strict(true);
        let mut copy = Runtime::new(
            State { calls: Rc::clone(&copy_calls) },
            view,
            (240.0, 220.0),
            Env::new(true, scale),
        );
        let mut fresh = Runtime::new(
            State { calls: Rc::clone(&fresh_calls) },
            view,
            (240.0, 220.0),
            Env::new(true, scale),
        );
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.set_system_reduced_motion(false);
            r.frame(0.0);
        }
        copy.paint.keep.force_copy = true;

        let thumb_idx = node_idx_by_key(&copy, "thumb-2");
        assert_eq!(
            copy.paint.keep.shift[thumb_idx].flags & HAS_UNBOXED_SHAPE,
            0,
            "scale={scale}: pure vector canvas_with must not be classified as HAS_UNBOXED_SHAPE"
        );
        assert!(
            copy.instances.iter().any(|q| q.params[1] == KIND_SEGMENT)
                && copy.instances.iter().any(|q| q.params[1] == KIND_TRIANGLE),
            "scale={scale}: canvas_with thumbnails should emit both KIND_SEGMENT and KIND_TRIANGLE"
        );

        let mut max_kept = 0usize;
        let mut saw_fractional_segment = false;
        let mut calls_after_warmup = None;
        for step in 0..14 {
            // 0.37 pt/frame produces fractional pixel scroll offsets on every scale.
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.wheel(120.0, 110.0, -0.37);
            }
            strict.frame(1.0 / 120.0);
            copy.frame(1.0 / 120.0);
            fresh.paint.keep.off_once = true;
            fresh.frame(1.0 / 120.0);

            assert_eq!(
                strict.paint_keep_mismatches(),
                0,
                "scale={scale} step={step}: strict PaintKeep mismatch"
            );
            assert_matches_fresh(
                &mut copy,
                &mut fresh,
                &format!("canvas_with scale={scale} step={step}"),
            );

            if copy
                .instances
                .iter()
                .any(|q| q.params[1] == KIND_SEGMENT && !whole(q.radii[1]))
            {
                saw_fractional_segment = true;
                max_kept = max_kept.max(copy.paint.keep.last_kept);
            }
            if step == 4 {
                calls_after_warmup = Some(copy_calls.get());
            }
        }
        assert!(
            saw_fractional_segment,
            "scale={scale}: test must exercise fractional segment coordinates under RigidGlide"
        );
        assert!(
            max_kept > 0,
            "scale={scale}: canvas_with vector thumbnails must hit PaintKeep shift copy during fractional scroll"
        );
        let warmup = calls_after_warmup.unwrap();
        assert!(
            copy_calls.get() <= warmup + 4,
            "scale={scale}: canvas_with closure calls should stay bounded during shift reuse (warmup={warmup}, end={})",
            copy_calls.get()
        );
    }
}

#[test]
fn canvas_with_view_box_rect_and_radial_gradient_glide_and_reuse_paint_keep_on_fractional_scroll() {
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
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.set_system_reduced_motion(false);
            r.frame(0.0);
        }
        copy.paint.keep.force_copy = true;

        let vb_idx = node_idx_by_key(&copy, "vb-2");
        assert_eq!(
            copy.paint.keep.shift[vb_idx].flags & HAS_UNBOXED_SHAPE,
            0,
            "scale={scale}: view_box canvas_with must not be classified as HAS_UNBOXED_SHAPE"
        );
        assert!(copy.instances.iter().any(|q| q.params[1] == KIND_RECT));
        assert!(copy.instances.iter().any(|q| q.params[1] == KIND_RADIAL));
        assert!(copy.instances.iter().any(|q| q.params[1] == KIND_TRIANGLE));

        let mut max_kept = 0usize;
        let mut saw_frac_rect = false;
        for step in 0..14 {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.wheel(120.0, 110.0, -0.37);
            }
            strict.frame(1.0 / 120.0);
            copy.frame(1.0 / 120.0);
            fresh.paint.keep.off_once = true;
            fresh.frame(1.0 / 120.0);

            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}");
            assert_matches_fresh(&mut copy, &mut fresh, &format!("view_box scale={scale} step={step}"));

            if copy
                .instances
                .iter()
                .any(|q| q.params[1] == KIND_RECT && !whole(q.rect[1]))
            {
                saw_frac_rect = true;
                max_kept = max_kept.max(copy.paint.keep.last_kept);
            }
        }
        assert!(
            saw_frac_rect,
            "scale={scale}: view_box Op::Rect must glide smoothly at fractional coordinates with RigidGlide"
        );
        assert!(
            max_kept > 0,
            "scale={scale}: view_box canvas_with must hit PaintKeep shift copy on fractional scroll"
        );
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
        copy.paint.keep.force_copy = true;

        let rect_idx = node_idx_by_key(&copy, "unboxed-rect-2");
        let stroke_idx = node_idx_by_key(&copy, "expanded-stroke-3");
        assert_ne!(
            copy.paint.keep.shift[rect_idx].flags & HAS_UNBOXED_SHAPE,
            0,
            "scale={scale}: unboxed Op::Rect must stay flagged HAS_UNBOXED_SHAPE"
        );
        assert_ne!(
            copy.paint.keep.shift[stroke_idx].flags & HAS_UNBOXED_SHAPE,
            0,
            "scale={scale}: expanded stroke with unquantized vertices must stay flagged HAS_UNBOXED_SHAPE"
        );

        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|_, tx| tx.scroll_to_instant_f64("scroll", 0.0, 4_200.0));
        }
        strict.frame(1.0 / 120.0);
        copy.frame(1.0 / 120.0);
        fresh.paint.keep.off_once = true;
        fresh.frame(1.0 / 120.0);
        assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale}: jump strict mismatch");
        assert_matches_fresh(&mut copy, &mut fresh, &format!("fail-closed jump scale={scale}"));

        for step in 0..10 {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.wheel(130.0, 120.0, -0.45);
            }
            strict.frame(1.0 / 120.0);
            copy.frame(1.0 / 120.0);
            fresh.paint.keep.off_once = true;
            fresh.frame(1.0 / 120.0);
            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}");
            assert_matches_fresh(&mut copy, &mut fresh, &format!("fail-closed scale={scale} step={step}"));
        }
    }
}

#[test]
fn retained_fallback_replays_canvas_with_vector_shapes_without_retry_across_fractional_pose() {
    struct State {
        ty: f32,
        late_drop_fallback: bool,
        calls: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut spec = RetainedLayerSpec::new(RetainedLayerId(6411))
            .with_translation(rune_motion::Vec2::new(0.0, s.ty));
        if !s.late_drop_fallback {
            spec = spec.with_traits(LayerTraits::SUPPORTED_2D.with_composing_ime());
        }
        let calls = Rc::clone(&s.calls);
        let mut pane = col()
            .key("ret-pane")
            .absolute(10.0, 20.0)
            .size(160.0, 120.0)
            .gap(6.0)
            .child(
                canvas_with(move |size, _scale| {
                    calls.set(calls.get() + 1);
                    let [w, h] = size;
                    Shape::new()
                        .fill(
                            vec![[2.0, h - 2.0], [w * 0.5, 2.0], [w - 2.0, h - 2.0]],
                            rgb(0.25, 0.75, 0.55),
                        )
                        .line([2.0, 4.0], [w - 2.0, h - 4.0], 1.5, LineCap::Round, Color::WHITE)
                })
                .key("ret-thumb")
                .size(28.0, 24.0),
            );
        if s.late_drop_fallback {
            // Triggers late fallback in `close_open_retained_capture` (`drop_hits > drop_start`)
            // so `apply_retained_fallback` runs directly on the Segment/Triangle slice.
            pane = pane.child(
                el().key("drop-zone")
                    .size(40.0, 16.0)
                    .on_drop_text(|_: &mut State, _, _| {}),
            );
        }
        el().w_full().h_full().child(pane.retained_layer(spec))
    }

    for late_drop_fallback in [false, true] {
        let calls = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            State { ty: 0.0, late_drop_fallback, calls: Rc::clone(&calls) },
            view,
            (240.0, 200.0),
            Env::new(true, 1.5),
        );
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);

        let pane_idx = node_idx_by_key(&rt, "ret-pane");
        assert!(
            !rt.subtree_has_unboxed_rect_shape(pane_idx),
            "late={late_drop_fallback}: vector canvas_with must not trigger unboxed-rect fallback guard"
        );
        let calls_after_init = calls.get();
        assert_eq!(calls_after_init, 1, "initial frame builds canvas_with exactly once");

        for &ty in &[0.375f32, 1.625, 4.25, 10.375] {
            rt.state.ty = ty;
            rt.invalidate();
            rt.frame(1.0 / 120.0);

            let bridge = rt.paint.present.as_deref().expect("present bridge active");
            assert!(
                bridge.fallback_fresh_ids.is_empty(),
                "late={late_drop_fallback} ty={ty}: vector canvas_with fallback must not retry_fallback_build: {:?}",
                bridge.fallback_fresh_ids
            );
            assert!(!bridge.retry_fallback_build, "retry_fallback_build must remain false");
            assert!(
                rt.instances.iter().any(|q| q.params[1] == KIND_SEGMENT)
                    && rt.instances.iter().any(|q| q.params[1] == KIND_TRIANGLE),
                "late={late_drop_fallback} ty={ty}: fallback replay must preserve Segment and Triangle instances"
            );
            assert_eq!(rt.paint_keep_mismatches(), 0);
        }
    }
}

#[test]
fn retained_fallback_still_fails_closed_for_unboxed_rect_shape_under_fractional_pose() {
    struct State {
        ty: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(6412))
            .with_translation(rune_motion::Vec2::new(0.0, s.ty))
            .with_traits(LayerTraits::SUPPORTED_2D.with_composing_ime());
        el().w_full().h_full().child(
            el().key("pane")
                .absolute(10.0, 20.0)
                .size(120.0, 40.0)
                .child(
                    canvas(Shape::new().rect([2.0, 2.0, 24.0, 16.0], Color::WHITE))
                        .key("unboxed-rect")
                        .size(32.0, 24.0),
                )
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(State { ty: 0.49 }, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    let pane_idx = node_idx_by_key(&rt, "pane");
    assert!(
        rt.subtree_has_unboxed_rect_shape(pane_idx),
        "pixel-snapped unboxed Op::Rect must be detected by retained fallback guard"
    );

    // Crossing 0.49 -> 0.51 px must bake through RigidGlide (easing smoothly without a 1 px jump).
    let rect_y = |rt: &Runtime<State>| {
        rt.instances
            .iter()
            .find(|q| q.params[1] == KIND_RECT && (q.rect[2] - 24.0).abs() < 1e-3)
            .expect("unboxed shape rect instance")
            .rect[1]
    };
    let y0 = rect_y(&rt);
    assert!(whole(y0), "resting unboxed rect must land crisp on whole pixel: {y0}");

    rt.state.ty = 0.51;
    rt.invalidate();
    let moving = rt.frame(1.0 / 120.0);
    let y1 = rect_y(&rt);
    assert!(
        (y1 - y0).abs() < 0.1,
        "unboxed Op::Rect fallback 0.49 -> 0.51 px must ease via RigidGlide without a 1 px step: y0={y0}, y1={y1}"
    );
    assert!(moving, "easing unboxed Op::Rect fallback must stay awake until settled");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn canvas_with_vector_thumbnails_hit_loop_step_scroll_fast_path_on_fractional_glide() {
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