use rune::{Cx, El, Env, GesturePhase, Mods, Runtime, Tx, WheelEvent, el};
use rune::machine::Effects;

use super::{
    Canvas, CanvasBounds, WheelMode, ZoomPan, ZoomPanEffect as Effect, ZoomPanEvent as Event,
    ZoomPanGeom as Geom, ZoomPanGesture as Gesture, ZoomPanView as View, step_gesture as step,
};

/// A 784 × 600 tree in a 320 × 480 pane.
fn tree(viewport: [f32; 2], min_scale: f32) -> Geom {
    Geom { content: [784.0, 600.0], viewport, padding: 0.0, min_scale, max_scale: 8.0, grows: false, bounds: CanvasBounds::Bounded }
}

fn close(a: f32, b: f32) -> bool { (a - b).abs() < 1e-3 }

#[test]
fn untouched_fits_and_refits_on_resize() {
    let z = ZoomPan::new();
    z.measure(tree([392.0, 480.0], 0.25));
    assert!(z.fitted());
    assert!(close(z.scale(), 0.5));
    let [x, _, w, _] = z.content_rect();
    assert!(close(x, 0.0) && close(w, 392.0));
    z.measure(tree([784.0, 900.0], 0.25));
    assert!(close(z.scale(), 1.0), "a fit doesn't grow past the content's size by default");
}

#[test]
fn min_scale_bounds_the_fit_and_leaves_it_pannable() {
    let mut z = ZoomPan::new();
    z.measure(tree([320.0, 480.0], 0.5));
    assert!(close(z.scale(), 0.5));
    assert!(z.overflows());
    let mut tx = Tx::default();
    assert!(z.pan_by([1000.0, 0.0], &mut tx));
    // Panned as far as the left edge: 392 wide in 320 leaves 36 each way.
    assert!(close(z.content_rect()[0], 0.0));
    assert!(!z.fitted());
}

#[test]
fn a_touched_view_survives_a_resize() {
    let mut z = ZoomPan::new();
    z.measure(tree([392.0, 480.0], 0.25));
    let mut tx = Tx::default();
    z.zoom_at(1.0, [0.0, 0.0], &mut tx);
    assert!(!z.fitted());
    z.measure(tree([500.0, 480.0], 0.25));
    assert!(close(z.scale(), 1.0));
    z.fit(&mut tx);
    assert!(z.fitted());
    assert!(close(z.scale(), 500.0 / 784.0));
}

#[test]
fn zoom_keeps_the_point_under_the_pointer() {
    let mut z = ZoomPan::new();
    z.measure(tree([392.0, 480.0], 0.25));
    let at = [100.0, 200.0];
    let before = z.to_content(at);
    z.zoom_at(1.5, at, &mut Tx::default());
    let after = z.to_content(at);
    assert!(close(before[0], after[0]) && close(before[1], after[1]), "{before:?} {after:?}");
    let back = z.to_viewport(after);
    assert!(close(back[0], at[0]) && close(back[1], at[1]));
}

#[test]
fn a_pan_that_changes_nothing_stays_fitted() {
    let mut z = ZoomPan::new();
    z.measure(tree([1000.0, 1000.0], 0.25));
    assert!(!z.pan_by([20.0, 20.0], &mut Tx::default()));
    assert!(z.fitted());
}

#[test]
fn gesture_pans_past_the_threshold_and_double_click_fits() {
    let mut g = Gesture::default();
    assert!(step(&mut g, Event::Down { view: View::Fit }).is_empty());
    assert!(step(&mut g, Event::Moved { travel: [1.0, 1.0] }).is_empty());
    assert_eq!(step(&mut g, Event::Moved { travel: [5.0, 0.0] }), Effects::one(Effect::Pan([5.0, 0.0])));
    assert_eq!(step(&mut g, Event::Moved { travel: [6.0, 1.0] }), Effects::one(Effect::Pan([1.0, 1.0])));
    assert!(step(&mut g, Event::Up { clicks: 2 }).is_empty(), "a drag isn't a double-click");
    step(&mut g, Event::Down { view: View::Fit });
    assert_eq!(step(&mut g, Event::Up { clicks: 2 }), Effects::one(Effect::Fit));
}

#[test]
fn a_cancelled_pan_puts_the_view_back() {
    let held = View::Held { scale: 2.0, pan: [10.0, 0.0] };
    let mut g = Gesture::default();
    step(&mut g, Event::Down { view: held });
    step(&mut g, Event::Moved { travel: [40.0, 0.0] });
    assert_eq!(step(&mut g, Event::Cancel), Effects::one(Effect::Restore(held)));
    assert_eq!(g, Gesture::Idle);
}

#[test]
fn touch_wheel_claims_zero_delta_and_clamped_pans_while_mouse_wheel_declines() {
    // Non-overflowing fit: mouse declines, touch claims without leaving fit.
    let mut z = ZoomPan::new();
    z.measure(tree([1000.0, 1000.0], 0.25));
    assert!(!z.handle_wheel(WheelEvent::new(0.0, 0.0).at(500.0, 500.0).phase(GesturePhase::Began), &mut Tx::default()));
    assert!(!z.handle_wheel(WheelEvent::new(20.0, 10.0).at(500.0, 500.0), &mut Tx::default()));
    assert!(z.handle_wheel(WheelEvent::new(0.0, 0.0).at(500.0, 500.0).phase(GesturePhase::Began).touch(true), &mut Tx::default()));
    assert!(z.handle_wheel(WheelEvent::new(20.0, 10.0).at(500.0, 500.0).phase(GesturePhase::Moved).touch(true), &mut Tx::default()));
    assert!(z.fitted());

    // Overflowing fit: zero-delta touch Began claims without leaving fit; clamped edge stays claimed.
    let mut z = ZoomPan::new();
    z.measure(tree([320.0, 480.0], 0.5));
    assert!(!z.handle_wheel(WheelEvent::new(0.0, 0.0).at(160.0, 240.0).phase(GesturePhase::Began), &mut Tx::default()));
    assert!(z.handle_wheel(WheelEvent::new(0.0, 0.0).at(160.0, 240.0).phase(GesturePhase::Began).touch(true), &mut Tx::default()));
    assert!(z.fitted());
    assert!(z.handle_wheel(WheelEvent::new(1000.0, 0.0).at(160.0, 240.0).phase(GesturePhase::Moved).touch(true), &mut Tx::default()));
    assert!(!z.fitted());
    assert!(close(z.content_rect()[0], 0.0));
    assert!(!z.handle_wheel(WheelEvent::new(10.0, 0.0).at(160.0, 240.0), &mut Tx::default()));
    assert!(z.handle_wheel(WheelEvent::new(10.0, 0.0).at(160.0, 240.0).phase(GesturePhase::Moved).touch(true), &mut Tx::default()));
}

#[test]
fn canvas_wheel_mode_zoom_routes_plain_wheel_to_zoom_and_shift_or_touch_to_pan() {
    struct App {
        zoom: ZoomPan,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        el().size(400.0, 300.0).child(
            Canvas::new(|a: &mut App| &mut a.zoom, [800.0, 600.0], el().size(800.0, 600.0))
                .wheel_mode(WheelMode::Zoom)
                .build(&s.zoom, [400.0, 300.0]),
        )
    }

    let mut rt = Runtime::new(App { zoom: ZoomPan::new() }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let initial_scale = rt.state.zoom.scale();

    // Plain mouse wheel zooms around pointer.
    rt.wheel_event(WheelEvent::new(0.0, 24.0).at(200.0, 150.0));
    rt.frame(1.0 / 60.0);
    let zoomed = rt.state.zoom.scale();
    assert!(zoomed > initial_scale);

    // Shift+wheel pans without changing scale.
    let pan_before = rt.state.zoom.resolved().1;
    rt.wheel_event(
        WheelEvent::new(20.0, -10.0)
            .at(200.0, 150.0)
            .mods(Mods { shift: true, ..Mods::default() }),
    );
    rt.frame(1.0 / 60.0);
    assert!(close(rt.state.zoom.scale(), zoomed));
    assert_ne!(rt.state.zoom.resolved().1, pan_before);

    // Two-finger touch scroll pans without changing scale.
    let pan_touch_before = rt.state.zoom.resolved().1;
    rt.wheel_event(WheelEvent::new(-15.0, 10.0).at(200.0, 150.0).touch(true));
    rt.frame(1.0 / 60.0);
    assert!(close(rt.state.zoom.scale(), zoomed));
    assert_ne!(rt.state.zoom.resolved().1, pan_touch_before);
}

#[test]
fn canvas_bounds_bounded_to_viewport_fits_padded_and_pans_edge_to_edge() {
    struct App {
        zoom: ZoomPan,
        bounds: CanvasBounds,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        el().size(400.0, 300.0).child(
            Canvas::new(|a: &mut App| &mut a.zoom, [800.0, 600.0], el().size(800.0, 600.0))
                .padding(24.0)
                .bounds(s.bounds)
                .build(&s.zoom, [400.0, 300.0]),
        )
    }

    // BoundedToViewport: fits inside 24pt padding, pans edge-to-edge (0..400, 0..300) when zoomed.
    let mut rt = Runtime::new(
        App { zoom: ZoomPan::new(), bounds: CanvasBounds::BoundedToViewport },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.state.zoom.overflows());
    let fitted = rt.state.zoom.content_rect();
    assert!(close(fitted[1], 24.0) && close(fitted[3], 252.0), "fitted must respect 24pt padding: {fitted:?}");

    rt.update(|s, tx| {
        s.zoom.zoom_at(1.0, [200.0, 150.0], tx);
        s.zoom.pan_by([10_000.0, 10_000.0], tx);
    });
    rt.frame(1.0 / 60.0);
    let top_left = rt.state.zoom.content_rect();
    assert!(close(top_left[0], 0.0) && close(top_left[1], 0.0), "BoundedToViewport top-left must clamp to 0: {top_left:?}");

    // Default Bounded still lets panned content stop 24pt inside the viewport edge.
    let mut rt_b = Runtime::new(
        App { zoom: ZoomPan::new(), bounds: CanvasBounds::Bounded },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_b.frame(0.0);
    rt_b.update(|s, tx| {
        s.zoom.zoom_at(1.0, [200.0, 150.0], tx);
        s.zoom.pan_by([10_000.0, 10_000.0], tx);
    });
    rt_b.frame(1.0 / 60.0);
    let top_left_b = rt_b.state.zoom.content_rect();
    assert!(close(top_left_b[0], 24.0) && close(top_left_b[1], 24.0), "Bounded top-left must keep 24pt padding: {top_left_b:?}");
}

#[test]
fn canvas_guards_non_finite_padding_content_extents_and_inverted_scale_bounds() {
    struct App {
        zoom: ZoomPan,
        size: [f32; 2],
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        el().size(400.0, 300.0).child(
            Canvas::new(|a: &mut App| &mut a.zoom, s.size, el().key("inner"))
                .build(&s.zoom, [400.0, 300.0]),
        )
    }

    // 1. Non-finite padding is ignored (preserving prior padding); negative finite clamps to 0.0.
    let padded = ZoomPan::new();
    drop(
        Canvas::new(|a: &mut App| &mut a.zoom, [800.0, 600.0], el())
            .padding(24.0)
            .padding(f32::NAN)
            .padding(f32::INFINITY)
            .padding(f32::NEG_INFINITY)
            .build(&padded, [400.0, 300.0]),
    );
    let fitted = padded.content_rect();
    assert!(close(fitted[1], 24.0) && close(fitted[3], 252.0), "non-finite padding must be ignored: {fitted:?}");

    let neg_padded = ZoomPan::new();
    drop(
        Canvas::new(|a: &mut App| &mut a.zoom, [800.0, 600.0], el())
            .padding(24.0)
            .padding(-10.0)
            .build(&neg_padded, [400.0, 300.0]),
    );
    let neg_fitted = neg_padded.content_rect();
    assert!(close(neg_fitted[1], 0.0) && close(neg_fitted[3], 300.0), "negative padding clamps to 0: {neg_fitted:?}");

    // 2. Inverted and non-finite/non-positive scale bounds clamp cleanly to min_scale.
    let mut scaled = ZoomPan::new();
    drop(
        Canvas::new(|a: &mut App| &mut a.zoom, [100.0, 100.0], el())
            .min_scale(2.0)
            .min_scale(f32::NAN)
            .min_scale(-1.0)
            .min_scale(0.0)
            .max_scale(0.5)
            .max_scale(f32::INFINITY)
            .max_scale(0.0)
            .build(&scaled, [400.0, 300.0]),
    );
    assert!(close(scaled.scale(), 2.0), "inverted bounds must clamp max_scale to min_scale: {}", scaled.scale());
    scaled.zoom_at(10.0, [200.0, 150.0], &mut Tx::default());
    assert!(close(scaled.scale(), 2.0));
    scaled.zoom_at(0.1, [200.0, 150.0], &mut Tx::default());
    assert!(close(scaled.scale(), 2.0));

    // 3. Non-finite and sub-unit content sizes sanitize to 1x1 for both geometry and layout.
    for bad_size in [[f32::NAN, -10.0], [f32::INFINITY, 0.0], [f32::NEG_INFINITY, 0.25]] {
        let mut rt = Runtime::new(App { zoom: ZoomPan::new(), size: bad_size }, view, (400.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let rect = rt.state.zoom.content_rect();
        assert!(rect.iter().all(|v| v.is_finite()), "content_rect finite for {bad_size:?}: {rect:?}");
        assert!(close(rect[2], 1.0) && close(rect[3], 1.0), "content_rect clamped to 1x1: {rect:?}");
        let inner = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("inner")).expect("inner").rect;
        assert!(inner.iter().all(|v| v.is_finite()), "inner rect finite for {bad_size:?}: {inner:?}");
        assert!(close(inner[2], 1.0) && close(inner[3], 1.0), "inner size clamped to 1x1: {inner:?}");
    }
}

#[test]
fn canvas_keeps_content_unmirrored_under_rtl_while_inheriting_direction() {
    use rune::{Direction, row};

    struct App {
        zoom: ZoomPan,
        dir: Direction,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let content = row()
            .key("inner")
            .child(el().key("first").size(30.0, 20.0))
            .child(el().key("second").size(30.0, 20.0));
        el().size(400.0, 300.0).dir(s.dir).child(
            Canvas::new(|a: &mut App| &mut a.zoom, [200.0, 120.0], content)
                .bounds(CanvasBounds::Unbounded)
                .build(&s.zoom, [400.0, 300.0]),
        )
    }

    fn rect_of(rt: &Runtime<App>, key: &str) -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
            .rect
    }

    fn mount(dir: Direction) -> Runtime<App> {
        let mut rt = Runtime::new(
            App { zoom: ZoomPan::new_unbounded(), dir },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, tx| {
            s.zoom.zoom_at(1.25, [200.0, 150.0], tx);
            s.zoom.pan_by([55.0, 20.0], tx);
        });
        rt.frame(1.0 / 60.0);
        rt
    }

    let ltr = mount(Direction::Ltr);
    let rtl = mount(Direction::Rtl);
    let ltr_inner = rect_of(&ltr, "inner");
    let rtl_inner = rect_of(&rtl, "inner");
    assert!(
        ltr_inner.iter().zip(rtl_inner.iter()).all(|(a, b)| close(*a, *b)),
        "canvas content shifted under RTL: ltr={ltr_inner:?} rtl={rtl_inner:?}"
    );
    assert!(rect_of(&ltr, "first")[0] < rect_of(&ltr, "second")[0]);
    assert!(rect_of(&rtl, "first")[0] > rect_of(&rtl, "second")[0]);
}
