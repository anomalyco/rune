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
use crate::present::{LayerTraits, RetainedLayerId, RetainedLayerSpec};
use crate::render::{KIND_RADIAL, KIND_RECT, KIND_SEGMENT, KIND_TRIANGLE, NO_CLIP, STOP_FADE_BIAS, pack_fade};
use crate::shape::Gradient;
use crate::{
    Color, Cx, El, Env, FontSmoothing, GrowthSpec, LineCap, Runtime, ScrollSpec, Shape, TextStyle,
    WheelEvent, canvas, canvas_with, col, el, row, text,
};

fn rgb(r: f32, g: f32, b: f32) -> Color { Color { r, g, b, a: 1.0 } }
fn whole(v: f32) -> bool { (v - v.round()).abs() < 1e-4 }

fn node_idx_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing node key {key:?}"))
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
fn retained_fallback_replays_canvas_with_vector_shapes_without_retry_and_matches_fresh_coords() {
    struct State {
        ty: f32,
        late_drop_fallback: bool,
        force_fresh_bake: bool,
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
            pane = pane.child(
                el().key("drop-zone")
                    .size(40.0, 16.0)
                    .on_drop_text(|_: &mut State, _, _| {}),
            );
        }
        if s.force_fresh_bake {
            // Zero-instance unboxed Op::Rect forces fresh RigidGlide bake as exact reference.
            pane = pane.child(
                canvas(Shape::new().rect([0.0, 0.0, 1.0, 1.0], Color::TRANSPARENT))
                    .key("fresh-sentinel")
                    .size(1.0, 1.0),
            );
        }
        el().w_full().h_full().child(pane.retained_layer(spec))
    }

    for late_drop_fallback in [false, true] {
        let calls = Rc::new(Cell::new(0));
        let fresh_calls = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            State { ty: 0.0, late_drop_fallback, force_fresh_bake: false, calls: Rc::clone(&calls) },
            view,
            (240.0, 200.0),
            Env::new(true, 1.5),
        );
        let mut fresh = Runtime::new(
            State { ty: 0.0, late_drop_fallback, force_fresh_bake: true, calls: fresh_calls },
            view,
            (240.0, 200.0),
            Env::new(true, 1.5),
        );
        for r in [&mut rt, &mut fresh] {
            r.set_system_reduced_motion(false);
            r.set_font_smoothing(FontSmoothing::WindfoilChromium);
            r.frame(0.0);
        }

        let pane_idx = node_idx_by_key(&rt, "ret-pane");
        assert!(
            !rt.core().subtree_has_unshiftable_shape(pane_idx),
            "late={late_drop_fallback}: vector canvas_with must not trigger unshiftable fallback guard"
        );
        assert_eq!(calls.get(), 1, "initial frame builds canvas_with exactly once");

        let mut saw_frac_seg = false;
        for &ty in &[0.375f32, 1.625, 4.25, 10.375] {
            for r in [&mut rt, &mut fresh] {
                r.state.ty = ty;
                r.invalidate();
                r.frame(1.0 / 120.0);
            }
            let bridge = rt.paint.present.as_deref().expect("present bridge active");
            assert!(
                bridge.fallback_fresh_ids.is_empty() && !bridge.retry_fallback_build,
                "late={late_drop_fallback} ty={ty}: vector fallback must not retry: {:?}",
                bridge.fallback_fresh_ids
            );
            assert!(
                rt.instances.iter().any(|q| q.params[1] == KIND_SEGMENT)
                    && rt.instances.iter().any(|q| q.params[1] == KIND_TRIANGLE),
                "late={late_drop_fallback} ty={ty}: missing Segment/Triangle instances"
            );
            assert_eq!(
                bytemuck::cast_slice::<Instance, u8>(&rt.instances),
                bytemuck::cast_slice::<Instance, u8>(&fresh.instances),
                "late={late_drop_fallback} ty={ty}: replayed retained fallback must match fresh coordinates bit-exact"
            );
            if rt.instances.iter().any(|q| q.params[1] == KIND_SEGMENT && !whole(q.radii[1])) {
                saw_frac_seg = true;
            }
            assert_eq!(rt.paint_keep_mismatches(), 0);
        }
        assert!(saw_frac_seg, "late={late_drop_fallback}: test must observe fractional Segment coords");

        // Static vector layer crossing 0.49 -> 0.51 px must ease via RigidGlide and match fresh
        // paint instead of snap-jumping 1 px.
        let mut static_rt = Runtime::new(State { ty: 0.49, late_drop_fallback, force_fresh_bake: false, calls: Rc::new(Cell::new(0)) }, view, (240.0, 200.0), Env::new(true, 1.0));
        let mut static_fresh = Runtime::new(State { ty: 0.49, late_drop_fallback, force_fresh_bake: true, calls: Rc::new(Cell::new(0)) }, view, (240.0, 200.0), Env::new(true, 1.0));
        for r in [&mut static_rt, &mut static_fresh] { r.set_system_reduced_motion(false); r.frame(0.0); }
        let seg_y = |r: &Runtime<State>| r.instances.iter().find(|q| q.params[1] == KIND_SEGMENT).expect("segment").radii[1];
        let y0 = seg_y(&static_rt);
        assert!(whole(y0), "late={late_drop_fallback}: resting vector y0 must be whole px: {y0}");
        assert_eq!(bytemuck::cast_slice::<Instance, u8>(&static_rt.instances), bytemuck::cast_slice::<Instance, u8>(&static_fresh.instances));

        static_rt.state.ty = 0.51;
        static_rt.invalidate();
        let moving = static_rt.frame(1.0 / 120.0);
        static_fresh.state.ty = 0.51;
        static_fresh.invalidate();
        let fresh_moving = static_fresh.frame(1.0 / 120.0);
        let sbridge = static_rt.paint.present.as_deref().expect("present bridge active");
        assert!(sbridge.fallback_fresh_ids.is_empty() && !sbridge.retry_fallback_build);
        let y1 = seg_y(&static_rt);
        assert!((y1 - y0).abs() < 0.1, "late={late_drop_fallback}: static vector 0.49 -> 0.51 must not snap-jump: y0={y0}, y1={y1}");
        assert_eq!(moving, fresh_moving);
        assert!(moving, "late={late_drop_fallback}: 0.49 -> 0.51 must stay awake until settled");
        assert_eq!(bytemuck::cast_slice::<Instance, u8>(&static_rt.instances), bytemuck::cast_slice::<Instance, u8>(&static_fresh.instances), "late={late_drop_fallback}: 0.49 -> 0.51 must match fresh paint bit-exact");
    }
}

#[test]
fn retained_fallback_fails_closed_for_unboxed_rect_and_expanded_stroke_and_repacks_fade() {
    struct State {
        ty: f32,
        expanded_stroke: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(6412))
            .with_translation(rune_motion::Vec2::new(0.0, s.ty))
            .with_traits(LayerTraits::SUPPORTED_2D.with_composing_ime());
        let child = if s.expanded_stroke {
            canvas(Shape::new().stroke(
                vec![[2.0, 2.0], [20.0, 2.0], [20.0, 16.0]],
                2.000012,
                Color::WHITE.alpha(0.5),
            ))
            .key("expanded-stroke")
            .size(32.0, 24.0)
        } else {
            canvas(Shape::new().rect([2.0, 2.0, 24.0, 16.0], Color::WHITE))
                .key("unboxed-rect")
                .size(32.0, 24.0)
        };
        el().w_full().h_full().child(
            el().key("pane")
                .absolute(10.0, 20.0)
                .size(120.0, 40.0)
                .child(child)
                .retained_layer(spec),
        )
    }

    for expanded_stroke in [false, true] {
        let mut rt = Runtime::new(
            State { ty: 0.49, expanded_stroke },
            view,
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        let pane_idx = node_idx_by_key(&rt, "pane");
        assert!(
            rt.core().subtree_has_unshiftable_shape(pane_idx),
            "expanded={expanded_stroke}: must be detected by retained fallback guard"
        );

        let sample_y = |rt: &Runtime<State>| {
            if expanded_stroke {
                rt.instances
                    .iter()
                    .find(|q| q.params[1] == KIND_TRIANGLE)
                    .expect("expanded stroke triangle")
                    .rect[1]
            } else {
                rt.instances
                    .iter()
                    .find(|q| q.params[1] == KIND_RECT && (q.rect[2] - 24.0).abs() < 1e-3)
                    .expect("unboxed shape rect instance")
                    .rect[1]
            }
        };
        let y0 = sample_y(&rt);
        rt.state.ty = 0.51;
        rt.invalidate();
        let moving = rt.frame(1.0 / 120.0);
        let y1 = sample_y(&rt);
        assert!(
            (y1 - y0).abs() < 0.1,
            "expanded={expanded_stroke}: 0.49 -> 0.51 px must ease via RigidGlide: y0={y0}, y1={y1}"
        );
        assert!(moving, "expanded={expanded_stroke}: easing fallback must stay awake until settled");
        assert_eq!(rt.paint_keep_mismatches(), 0);
    }

    // Tightening a closed faded edge without its exact unquantized origin (24 px fade at y=100,
    // clip 101 -> 102, where repacking from the quantized byte yields 10 instead of 11) must fail
    // closed and leave `inst.fade` unmodified so fallback retries via fresh paint.
    let fade_origin = [0.0, 100.0, 200.0, 300.0];
    let fade_prev = [0.0, 101.0, 200.0, 300.0];
    let fade_next = [0.0, 102.0, 200.0, 300.0];
    let fade_w = [0.0, 24.0, 0.0, 0.0];
    let initial_fade = pack_fade(fade_w, fade_origin, fade_prev);
    let exact_next_fade = pack_fade(fade_w, fade_origin, fade_next);
    assert_eq!(exact_next_fade[2].to_le_bytes()[1], 11);
    let mut closed_inst = Instance {
        rect: [0.0, 101.0, 50.0, 50.0],
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: fade_prev,
        fade: initial_fade,
    };
    assert!(
        !crate::runtime::paint::retained::repack_fade_for_clip(
            &mut closed_inst,
            fade_prev,
            fade_next,
            [0.0; 4],
            NO_CLIP,
        ),
        "tightening a closed faded edge without unquantized origin must fail closed"
    );
    assert_eq!(closed_inst.fade, initial_fade);

    // Tightening only an unfaded edge while the faded edge stays unchanged succeeds cleanly.
    let side_tight = [10.0, 101.0, 200.0, 300.0];
    assert!(crate::runtime::paint::retained::repack_fade_for_clip(
        &mut closed_inst,
        fade_prev,
        side_tight,
        [0.0; 4],
        NO_CLIP,
    ));
    assert_eq!(closed_inst.fade, initial_fade);

    // Open edges with exact unquantized `outer_fade` / `outer_fade_origin` repack bit-exact.
    let mut open_24 = Instance {
        clip: fade_next,
        fade: pack_fade(fade_w, fade_origin, NO_CLIP),
        ..closed_inst
    };
    assert!(crate::runtime::paint::retained::repack_fade_for_clip(
        &mut open_24,
        NO_CLIP,
        fade_next,
        fade_w,
        fade_origin,
    ));
    assert_eq!(open_24.fade, exact_next_fade);
    assert_eq!(open_24.fade[2].to_le_bytes()[1], 11);

    let outer_w = [16.0, -24.0, 0.0, STOP_FADE_BIAS + 32.0];
    let outer_origin = [10.0, 20.0, 210.0, 220.0];
    let outer_next = [14.0, 32.0, 210.0, 212.0];
    let mut outer_inst = Instance {
        clip: outer_next,
        fade: pack_fade(outer_w, outer_origin, NO_CLIP),
        ..closed_inst
    };
    assert!(crate::runtime::paint::retained::repack_fade_for_clip(
        &mut outer_inst,
        NO_CLIP,
        outer_next,
        outer_w,
        outer_origin,
    ));
    assert_eq!(outer_inst.fade, pack_fade(outer_w, outer_origin, outer_next));

    // End-to-end: outer clip tightening an inner 24 px fade (origin y=100, inner clip 101 -> outer
    // clip 102) fails closed to fresh paint and emits exact fade offset byte 11 (matching plain).
    fn fade_fallback_view(with_retained: &bool, _: &mut Cx<bool>) -> El {
        let inner = el()
            .absolute(0.0, -2.0)
            .size(200.0, 200.0)
            .clip_fade(0.0, 24.0, 0.0, 0.0)
            .child(
                el().absolute(0.0, 1.0)
                    .size(200.0, 199.0)
                    .clip_fade(0.0, 0.0, 0.0, 0.0)
                    .child(el().size(50.0, 50.0).fill(Color::WHITE)),
            );
        let inner = if *with_retained {
            inner.retained_layer(RetainedLayerSpec::new(RetainedLayerId(6413)))
        } else {
            inner
        };
        el().w_full().h_full().child(
            el().absolute(0.0, 102.0)
                .size(200.0, 200.0)
                .clip_fade(0.0, 0.0, 0.0, 0.0)
                .child(inner),
        )
    }
    let mut retained_fade_rt = Runtime::new(true, fade_fallback_view, (240.0, 320.0), Env::new(true, 1.0));
    let mut plain_fade_rt = Runtime::new(false, fade_fallback_view, (240.0, 320.0), Env::new(true, 1.0));
    retained_fade_rt.frame(0.0);
    plain_fade_rt.frame(0.0);
    let fade_bridge = retained_fade_rt.paint.present.as_deref().expect("present bridge active");
    assert!(
        fade_bridge.fallback_fresh_ids.iter().any(|&(id, _)| id == RetainedLayerId(6413)),
        "tightened closed fade edge must bail to fresh paint: {:?}",
        fade_bridge.fallback_fresh_ids
    );
    let rect_inst = retained_fade_rt
        .instances
        .iter()
        .find(|q| q.params[1] == KIND_RECT)
        .expect("faded white rect");
    assert_eq!(rect_inst.clip, fade_next);
    assert_eq!(rect_inst.fade, exact_next_fade);
    assert_eq!(rect_inst.fade[2].to_le_bytes()[1], 11);
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&retained_fade_rt.instances),
        bytemuck::cast_slice::<Instance, u8>(&plain_fade_rt.instances),
        "fresh-painted fade fallback must match plain non-retained paint bit-exact"
    );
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
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some("scroll"))
            .unwrap();
        assert_eq!(
            strict.paint.keep.or_init().recorded_unboxed_shape(vp_idx, strict.tree.nodes_gen()),
            Some(true),
            "step={step}: scroll viewport must retain HAS_UNBOXED_SHAPE in PaintKeep shift flags"
        );
        assert!(
            !strict.tree.has_retained_layer,
            "step={step}: virtual viewport with HAS_UNBOXED_SHAPE must not arm auto-pose"
        );
        assert_eq!(strict.paint_keep_mismatches(), 0, "step={step}: strict mismatch");
        assert_matches_fresh(&mut copy, &mut fresh, &format!("unboxed-siblings step={step}"));
        if copy.paint.keep.or_init().last_kept > 0 {
            saw_sibling_shift = true;
        }
        #[cfg(debug_assertions)]
        {
            let shifted_plan = strict.tree.nodes.iter().enumerate().find_map(|(idx, n)| {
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
            let any_leaf_shifted = strict.tree.nodes.iter().enumerate().any(|(idx, n)| {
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
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("scroll"))
        .unwrap();
    assert!(
        !rt.tree.has_retained_layer,
        "cold-generation rebuild with unboxed shape must not arm auto-pose before shift flags record"
    );
    assert_eq!(
        rt.paint.keep.or_init().recorded_unboxed_shape(vp_idx, rt.tree.nodes_gen()),
        Some(true),
        "first paint after rebuild must record HAS_UNBOXED_SHAPE for the new nodes_gen"
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);
}
