use std::cell::RefCell;
use std::rc::Rc;

use rune_motion::NodeId;

use super::{GlideTo, ScrollMode, XMotion};
use crate::runtime::TouchPhase;
use crate::runtime::scroll::touch::{
    CATCH_MOMENTUM_VEL, CaughtScroll, RUBBER_DIM, StretchCurve, TouchEvent, TouchScroll,
    inv_rubber_band, rubber_band, step,
};
use crate::{
    Cx, El, Env, OverscrollBehavior, Runtime, ScrollPos, ScrollSnapAlign, ScrollSnapType,
    ScrollSource, ScrollSpec, WheelEvent, col, el, memo, row,
};

const FRAME: f64 = 1.0 / 60.0;

type OffsetLog = Rc<RefCell<Vec<ScrollPos>>>;

fn node_id<S: 'static>(rt: &Runtime<S>, key: &str) -> rune_motion::NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("missing scroll node")
        .id
}

fn settle<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) -> usize {
    for i in 0..max_frames {
        if !rt.frame(FRAME) {
            return i + 1;
        }
    }
    panic!("touch bounce never settled within {max_frames} frames");
}

#[test]
fn always_bounce_y_bounces_both_directions_and_rebounds_when_content_fits() {
    #[derive(Clone)]
    struct Cfg {
        bounce_y: bool,
        log: OffsetLog,
    }
    let make = |bounce_y: bool| {
        let log: OffsetLog = Rc::new(RefCell::new(Vec::new()));
        let mut rt = Runtime::new(
            Cfg { bounce_y, log: log.clone() },
            |cfg: &Cfg, _: &mut Cx<Cfg>| {
                let log = cfg.log.clone();
                col()
                    .key("vp")
                    .size(300.0, 400.0)
                    .scroll(ScrollSpec::default())
                    .always_bounce_y(cfg.bounce_y)
                    .on_scroll_offset(move |pos: ScrollPos| {
                        log.borrow_mut().push(pos);
                    })
                    .child(el().w_full().h(180.0))
            },
            (300.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let vp = node_id(&rt, "vp");
        log.borrow_mut().clear();
        (rt, log, vp)
    };

    // Default (always_bounce_y = false): non-overflowing viewport stays flush at 0.
    let (mut rt_off, log_off, vp_off) = make(false);
    assert_eq!(rt_off.scroll.scrolls[&vp_off].max, 0.0);
    assert_eq!(rt_off.core().touch_scroll_at_axis(150.0, 100.0, false), None);
    rt_off.touch(1, TouchPhase::Started, 150.0, 100.0, 0.0);
    rt_off.touch(1, TouchPhase::Moved, 150.0, 220.0, 0.02);
    rt_off.frame(FRAME);
    assert_eq!(rt_off.scroll.scrolls[&vp_off].offset, 0.0);
    assert!(log_off.borrow().is_empty());

    // Opted in (always_bounce_y = true): pulls down (negative offset) and up (positive offset)
    // with rubber_band(..., 0.0), keeps max == 0.0, emits Direct, and rebounds to 0.0 on release.
    let (mut rt, log, vp) = make(true);
    assert_eq!(rt.scroll.scrolls[&vp].max, 0.0);
    assert_eq!(rt.core().touch_scroll_at_axis(150.0, 100.0, false), Some(vp));

    // Downward finger pull -> negative elastic offset.
    rt.touch(1, TouchPhase::Started, 150.0, 100.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 150.0, 220.0, 0.02);
    rt.frame(FRAME);
    let expected_down = rubber_band(-120.0, 0.0);
    assert_eq!(rt.scroll.scrolls[&vp].max, 0.0, "must not invent scroll range");
    assert!(
        (rt.scroll.scrolls[&vp].offset - expected_down).abs() < 1e-4,
        "expected {expected_down}, got {}",
        rt.scroll.scrolls[&vp].offset
    );
    {
        let events = log.borrow();
        assert!(!events.is_empty());
        let last = *events.last().unwrap();
        assert_eq!(last.source, ScrollSource::Direct);
        assert_eq!(last.max, [0.0, 0.0]);
        assert!((f64::from(last.offset[1]) - expected_down).abs() < 1e-3);
    }

    // Reversing past start pulls upward -> positive elastic offset.
    log.borrow_mut().clear();
    rt.touch(1, TouchPhase::Moved, 150.0, 20.0, 0.04);
    rt.frame(FRAME);
    let expected_up = rubber_band(80.0, 0.0);
    assert_eq!(rt.scroll.scrolls[&vp].max, 0.0);
    assert!(
        (rt.scroll.scrolls[&vp].offset - expected_up).abs() < 1e-4,
        "expected {expected_up}, got {}",
        rt.scroll.scrolls[&vp].offset
    );
    assert_eq!(log.borrow().last().unwrap().source, ScrollSource::Direct);

    // Release rebounds back to 0.0 via EdgeReturn and clears touch_scroll.
    log.borrow_mut().clear();
    rt.touch(1, TouchPhase::Ended, 150.0, 20.0, 0.08);
    let frames = settle(&mut rt, 180);
    assert!(frames > 1, "normal release must animate elastic rebound");
    assert_eq!(rt.scroll.scrolls[&vp].offset, 0.0);
    assert_eq!(rt.scroll.scrolls[&vp].max, 0.0);
    assert!(rt.pointer.touch_scroll().is_none());
    assert!(!log.borrow().is_empty());
    assert!(log.borrow().iter().all(|p| p.source == ScrollSource::EdgeReturn && p.max == [0.0, 0.0]));
}

#[test]
fn always_bounce_x_and_both_axes_bounce_when_content_fits() {
    // 1. Horizontal-only scroll_x with always_bounce_x(true).
    let log_x: OffsetLog = Rc::new(RefCell::new(Vec::new()));
    let mut rt_x = Runtime::new(
        log_x.clone(),
        |log: &OffsetLog, _: &mut Cx<OffsetLog>| {
            let log = log.clone();
            col()
                .key("strip")
                .size(300.0, 100.0)
                .scroll_x()
                .always_bounce_x(true)
                .on_scroll_offset(move |pos: ScrollPos| log.borrow_mut().push(pos))
                .child(el().size(120.0, 100.0))
        },
        (300.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_x.frame(0.0);
    let strip = node_id(&rt_x, "strip");
    log_x.borrow_mut().clear();
    assert_eq!(rt_x.scroll.scrolls[&strip].x.max, 0.0);
    assert_eq!(rt_x.core().touch_scroll_at_axis(150.0, 50.0, true), Some(strip));

    // Drag right -> negative x offset; drag left -> positive x offset.
    rt_x.touch(1, TouchPhase::Started, 150.0, 50.0, 0.0);
    rt_x.touch(1, TouchPhase::Moved, 270.0, 50.0, 0.02);
    rt_x.frame(FRAME);
    assert!((rt_x.scroll.scrolls[&strip].x.offset - rubber_band(-120.0, 0.0)).abs() < 1e-4);
    assert_eq!(rt_x.scroll.scrolls[&strip].x.max, 0.0);
    assert_eq!(log_x.borrow().last().unwrap().source, ScrollSource::Direct);

    rt_x.touch(1, TouchPhase::Moved, 70.0, 50.0, 0.04);
    rt_x.frame(FRAME);
    assert!((rt_x.scroll.scrolls[&strip].x.offset - rubber_band(80.0, 0.0)).abs() < 1e-4);

    rt_x.touch(1, TouchPhase::Ended, 70.0, 50.0, 0.08);
    settle(&mut rt_x, 180);
    assert_eq!(rt_x.scroll.scrolls[&strip].x.offset, 0.0);
    assert_eq!(rt_x.scroll.scrolls[&strip].x.max, 0.0);

    // 2. Two-axis scroll_xy with always_bounce(true) bounces both X and Y independently.
    let mut rt_xy = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .key("canvas")
                .size(300.0, 300.0)
                .scroll_xy()
                .always_bounce(true)
                .child(el().size(100.0, 100.0))
        },
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_xy.frame(0.0);
    let canvas = node_id(&rt_xy, "canvas");
    assert_eq!(rt_xy.scroll.scrolls[&canvas].max, 0.0);
    assert_eq!(rt_xy.scroll.scrolls[&canvas].x.max, 0.0);

    rt_xy.touch(1, TouchPhase::Started, 150.0, 150.0, 0.0);
    rt_xy.touch(1, TouchPhase::Moved, 150.0, 250.0, 0.02);
    rt_xy.frame(FRAME);
    assert!((rt_xy.scroll.scrolls[&canvas].offset - rubber_band(-100.0, 0.0)).abs() < 1e-4);
    rt_xy.touch(1, TouchPhase::Ended, 150.0, 250.0, 0.06);
    settle(&mut rt_xy, 180);
    assert_eq!(rt_xy.scroll.scrolls[&canvas].offset, 0.0);

    rt_xy.touch(2, TouchPhase::Started, 150.0, 150.0, 1.0);
    rt_xy.touch(2, TouchPhase::Moved, 250.0, 150.0, 1.02);
    rt_xy.frame(FRAME);
    assert!((rt_xy.scroll.scrolls[&canvas].x.offset - rubber_band(-100.0, 0.0)).abs() < 1e-4);
    rt_xy.touch(2, TouchPhase::Ended, 250.0, 150.0, 1.06);
    settle(&mut rt_xy, 180);
    assert_eq!(rt_xy.scroll.scrolls[&canvas].x.offset, 0.0);
}

#[test]
fn always_bounce_respects_overscroll_behavior_none_and_contain() {
    let make = |behavior: OverscrollBehavior| {
        let mut rt = Runtime::new(
            behavior,
            |b: &OverscrollBehavior, _: &mut Cx<OverscrollBehavior>| {
                col()
                    .key("vp")
                    .size(300.0, 300.0)
                    .scroll_xy()
                    .always_bounce(true)
                    .overscroll_behavior(*b)
                    .child(el().size(100.0, 100.0))
            },
            (300.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let vp = node_id(&rt, "vp");
        (rt, vp)
    };

    // OverscrollBehavior::None suppresses bounce on both axes.
    let (mut rt_none, vp_none) = make(OverscrollBehavior::None);
    assert_eq!(rt_none.core().touch_scroll_at_axis(150.0, 150.0, false), None);
    assert_eq!(rt_none.core().touch_scroll_at_axis(150.0, 150.0, true), None);
    rt_none.touch(1, TouchPhase::Started, 150.0, 100.0, 0.0);
    rt_none.touch(1, TouchPhase::Moved, 150.0, 220.0, 0.02);
    rt_none.frame(FRAME);
    assert_eq!(rt_none.scroll.scrolls[&vp_none].offset, 0.0);
    rt_none.touch(1, TouchPhase::Ended, 150.0, 220.0, 0.04);
    rt_none.touch(2, TouchPhase::Started, 100.0, 150.0, 0.1);
    rt_none.touch(2, TouchPhase::Moved, 220.0, 150.0, 0.12);
    rt_none.frame(FRAME);
    assert_eq!(rt_none.scroll.scrolls[&vp_none].x.offset, 0.0);

    // OverscrollBehavior::Contain still permits local bounce.
    let (mut rt_contain, vp_contain) = make(OverscrollBehavior::Contain);
    assert_eq!(rt_contain.core().touch_scroll_at_axis(150.0, 150.0, false), Some(vp_contain));
    rt_contain.touch(1, TouchPhase::Started, 150.0, 100.0, 0.0);
    rt_contain.touch(1, TouchPhase::Moved, 150.0, 220.0, 0.02);
    rt_contain.frame(FRAME);
    assert!((rt_contain.scroll.scrolls[&vp_contain].offset - rubber_band(-120.0, 0.0)).abs() < 1e-4);
}

#[test]
fn always_bounce_under_reduced_motion_reports_direct_pull_and_snaps_to_zero_on_release() {
    let log: OffsetLog = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        log.clone(),
        |log: &OffsetLog, _: &mut Cx<OffsetLog>| {
            let log = log.clone();
            col()
                .key("vp")
                .size(300.0, 400.0)
                .scroll(ScrollSpec::default())
                .always_bounce_y(true)
                .on_scroll_offset(move |pos: ScrollPos| log.borrow_mut().push(pos))
                .child(el().w_full().h(150.0))
        },
        (300.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    let vp = node_id(&rt, "vp");
    log.borrow_mut().clear();

    // Direct pull reports elastic offset while held so pull-to-refresh still works.
    rt.touch(1, TouchPhase::Started, 150.0, 80.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 150.0, 200.0, 0.02);
    rt.frame(FRAME);
    let expected = rubber_band(-120.0, 0.0);
    assert!((rt.scroll.scrolls[&vp].offset - expected).abs() < 1e-4);
    assert_eq!(log.borrow().len(), 1);
    assert_eq!(log.borrow()[0].source, ScrollSource::Direct);
    assert_eq!(log.borrow()[0].max, [0.0, 0.0]);

    // Release snaps flush to 0.0 in one frame with no spring animation.
    log.borrow_mut().clear();
    rt.touch(1, TouchPhase::Ended, 150.0, 200.0, 0.04);
    assert!(!rt.frame(FRAME), "reduced-motion release must snap in one frame");
    assert_eq!(rt.scroll.scrolls[&vp].offset, 0.0);
    assert!(rt.pointer.touch_scroll().is_none());
    assert_eq!(log.borrow().len(), 1);
    assert_eq!(log.borrow()[0].offset[1], 0.0);
    assert_eq!(log.borrow()[0].source, ScrollSource::EdgeReturn);
}

#[test]
fn always_bounce_leaves_mouse_wheel_bubbling_and_memo_updates_intact() {
    fn nested(bounce_inner: &bool, _: &mut Cx<bool>) -> El {
        let on = *bounce_inner;
        col()
            .key("outer")
            .size(300.0, 300.0)
            .scroll(ScrollSpec::default())
            .child(memo("inner", on, move || {
                col()
                    .key("inner")
                    .size(300.0, 200.0)
                    .scroll(ScrollSpec::default())
                    .always_bounce_y(on)
                    .child(el().w_full().h(100.0))
            }))
            .child(el().w_full().h(800.0))
    }

    let mut rt = Runtime::new(true, nested, (300.0, 300.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(false);
    rt.frame(0.0);
    let outer = node_id(&rt, "outer");
    let inner = node_id(&rt, "inner");
    assert_eq!(rt.scroll.scrolls[&inner].max, 0.0);
    assert!(rt.scroll.scrolls[&outer].max > 0.0);

    // Wheel path (`scroll_at_axis` + mouse wheel) skips non-overflowing inner and scrolls outer.
    assert_eq!(rt.scroll_at_axis(150.0, 100.0, false), Some(outer));
    assert_eq!(rt.core().touch_scroll_at_axis(150.0, 100.0, false), Some(inner));

    rt.wheel_event(WheelEvent::new(0.0, -80.0).at(150.0, 100.0));
    assert_eq!(rt.scroll.scrolls[&inner].offset, 0.0);
    assert!((rt.scroll.scrolls[&outer].offset - 80.0).abs() < 0.1);

    rt.frame(1.0);
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(150.0, 100.0).notch(true));
    settle(&mut rt, 120);
    assert_eq!(rt.scroll.scrolls[&inner].offset, 0.0);
    assert!((rt.scroll.scrolls[&outer].offset - 120.0).abs() < 0.5);

    // Touch drag over inner bounces inner without moving outer.
    let outer_before = rt.scroll.scrolls[&outer].offset;
    rt.touch(1, TouchPhase::Started, 150.0, 60.0, 2.0);
    rt.touch(1, TouchPhase::Moved, 150.0, 160.0, 2.02);
    rt.frame(FRAME);
    assert!((rt.scroll.scrolls[&inner].offset - rubber_band(-100.0, 0.0)).abs() < 1e-4);
    assert_eq!(rt.scroll.scrolls[&outer].offset, outer_before);
    rt.touch(1, TouchPhase::Ended, 150.0, 160.0, 2.06);
    settle(&mut rt, 180);
    assert_eq!(rt.scroll.scrolls[&inner].offset, 0.0);

    // Toggling always_bounce_y off through memo invalidates cached ScrollEdges and restores
    // bubbling for touch drags too (y = 40.0 stays over inner while outer is scrolled to 120.0).
    assert_eq!(rt.core().touch_scroll_at_axis(150.0, 40.0, false), Some(inner));
    rt.update(|on, _| *on = false);
    rt.frame(FRAME);
    assert_eq!(rt.core().touch_scroll_at_axis(150.0, 40.0, false), Some(outer));
}

#[test]
fn mouse_wheel_over_mid_rebound_always_bounce_child_scrolls_parent() {
    // 1. Vertical outer scroller around a zero-range always_bounce_y child.
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .key("outer")
                .size(300.0, 300.0)
                .scroll(ScrollSpec::default())
                .child(
                    col()
                        .key("inner")
                        .size(300.0, 200.0)
                        .scroll(ScrollSpec::default())
                        .always_bounce_y(true)
                        .child(el().w_full().h(100.0)),
                )
                .child(el().w_full().h(800.0))
        },
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.set_trackpad_momentum(false);
    rt.frame(0.0);
    let outer = node_id(&rt, "outer");
    let inner = node_id(&rt, "inner");
    assert_eq!(rt.scroll.scrolls[&inner].max, 0.0);

    // Pull inner downward (offset < 0.0) and release so it is actively rebounding.
    rt.touch(1, TouchPhase::Started, 150.0, 60.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 150.0, 180.0, 0.02);
    rt.frame(FRAME);
    rt.touch(1, TouchPhase::Ended, 150.0, 180.0, 0.06);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&inner].offset < -1.0, "inner must be mid-rebound (< 0)");

    // Downward mouse wheel over mid-rebound inner must bubble to outer (not swallowed by cur < 0.0).
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(150.0, 60.0));
    assert!(
        (rt.scroll.scrolls[&outer].offset - 50.0).abs() < 0.1,
        "parent must scroll down past mid-rebound child, got {}",
        rt.scroll.scrolls[&outer].offset
    );
    settle(&mut rt, 180);

    // Pull inner upward (offset > 0.0) and release so it is actively rebounding from positive side.
    rt.touch(2, TouchPhase::Started, 150.0, 120.0, 4.0);
    rt.touch(2, TouchPhase::Moved, 150.0, 20.0, 4.02);
    rt.frame(FRAME);
    rt.touch(2, TouchPhase::Ended, 150.0, 20.0, 4.06);
    rt.frame(FRAME);
    assert!(rt.scroll.scrolls[&inner].offset > 1.0, "inner must be mid-rebound (> 0)");

    // Upward mouse wheel over mid-rebound inner must bubble to outer (not swallowed by cur > 0.0).
    rt.wheel_event(WheelEvent::new(0.0, 40.0).at(150.0, 60.0));
    assert!(
        (rt.scroll.scrolls[&outer].offset - 10.0).abs() < 0.1,
        "parent must scroll up past mid-rebound child, got {}",
        rt.scroll.scrolls[&outer].offset
    );

    // 2. Horizontal scroll_x_wheel parent around a zero-range always_bounce_y child mid-rebound.
    let mut rt_x = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .key("strip")
                .size(300.0, 200.0)
                .scroll_x()
                .scroll_x_wheel(true)
                .child(
                    row()
                        .child(
                            col()
                                .key("inner_y")
                                .size(300.0, 200.0)
                                .scroll(ScrollSpec::default())
                                .always_bounce_y(true)
                                .child(el().w_full().h(100.0)),
                        )
                        .child(el().size(600.0, 200.0)),
                )
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_x.frame(0.0);
    let strip = node_id(&rt_x, "strip");
    let inner_y = node_id(&rt_x, "inner_y");
    assert_eq!(rt_x.scroll.scrolls[&inner_y].max, 0.0);
    assert!(rt_x.scroll.scrolls[&strip].x.max > 0.0);

    rt_x.touch(1, TouchPhase::Started, 150.0, 60.0, 0.0);
    rt_x.touch(1, TouchPhase::Moved, 150.0, 180.0, 0.02);
    rt_x.frame(FRAME);
    rt_x.touch(1, TouchPhase::Ended, 150.0, 180.0, 0.06);
    rt_x.frame(FRAME);
    assert!(rt_x.scroll.scrolls[&inner_y].offset < -1.0, "inner_y must be mid-rebound");

    rt_x.wheel_event(WheelEvent::new(0.0, -60.0).at(150.0, 60.0).notch(true));
    settle(&mut rt_x, 180);
    assert!(
        rt_x.scroll.scrolls[&strip].x.offset > 0.5,
        "scroll_x_wheel parent must still scroll past mid-rebound zero-range child, got {}",
        rt_x.scroll.scrolls[&strip].x.offset
    );
}

#[test]
fn rubber_band_and_stretch_curves_handle_negative_or_non_finite_bounds_and_inputs() {
    for bad_max in [-50.0, -0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for sample in [-120.0, 0.0, 80.0] {
            assert_eq!(rubber_band(sample, bad_max), rubber_band(sample, 0.0));
            assert_eq!(inv_rubber_band(sample, bad_max), inv_rubber_band(sample, 0.0));
            for curve in [StretchCurve::Touch, StretchCurve::HostTrackpad] {
                assert_eq!(curve.stretch(sample, bad_max), curve.stretch(sample, 0.0));
                assert_eq!(curve.inv_stretch(sample, bad_max), curve.inv_stretch(sample, 0.0));
            }
        }
    }

    for (max, hi) in [(200.0, 200.0), (0.0, 0.0), (-15.0, 0.0), (f64::NAN, 0.0)] {
        assert_eq!(rubber_band(f64::NAN, max), 0.0);
        assert_eq!(rubber_band(f64::INFINITY, max), hi + RUBBER_DIM);
        assert_eq!(rubber_band(f64::NEG_INFINITY, max), -RUBBER_DIM);
        assert_eq!(inv_rubber_band(f64::NAN, max), 0.0);
        assert_eq!(inv_rubber_band(f64::INFINITY, max), hi);
        assert_eq!(inv_rubber_band(f64::NEG_INFINITY, max), 0.0);

        for curve in [StretchCurve::Touch, StretchCurve::HostTrackpad] {
            assert_eq!(curve.stretch(f64::NAN, max), 0.0);
            assert_eq!(curve.stretch(f64::INFINITY, max), hi + RUBBER_DIM);
            assert_eq!(curve.stretch(f64::NEG_INFINITY, max), -RUBBER_DIM);
            assert_eq!(curve.inv_stretch(f64::NAN, max), 0.0);
            assert_eq!(curve.inv_stretch(f64::INFINITY, max), hi);
            assert_eq!(curve.inv_stretch(f64::NEG_INFINITY, max), 0.0);
        }
    }

    for curve in [StretchCurve::Touch, StretchCurve::HostTrackpad] {
        for raw in [-60.0, 0.0, 90.0, 260.0] {
            let stretched = curve.stretch(raw, 200.0);
            assert!((curve.inv_stretch(stretched, 200.0) - raw).abs() < 1e-6);
        }
    }
}

#[test]
fn vertical_touch_pan_recovers_after_pending_stop_and_never_inherits_other_viewport_origin() {
    let (page, other) = (NodeId(10), NodeId(20));

    let mut state = None;
    let _ = step(&mut state, TouchEvent::Pan { horizontal: false, across: None, vertical: Some((page, 42.0)) });
    assert_eq!(
        state,
        Some(TouchScroll::Dragging { id: page, origin: 42.0, horizontal: false, curve: StretchCurve::Touch })
    );

    let mut state = Some(TouchScroll::Held { id: other, origin: 250.0, horizontal: false, curve: StretchCurve::Touch });
    let _ = step(&mut state, TouchEvent::Pan { horizontal: false, across: None, vertical: Some((page, 42.0)) });
    assert_eq!(
        state,
        Some(TouchScroll::Dragging { id: page, origin: 42.0, horizontal: false, curve: StretchCurve::Touch }),
        "must never inherit another viewport's held origin"
    );

    let mut state = Some(TouchScroll::Held { id: page, origin: 18.0, horizontal: false, curve: StretchCurve::Touch });
    let _ = step(&mut state, TouchEvent::Pan { horizontal: false, across: None, vertical: Some((page, 42.0)) });
    assert_eq!(
        state,
        Some(TouchScroll::Dragging { id: page, origin: 18.0, horizontal: false, curve: StretchCurve::Touch })
    );

    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            row().size(300.0, 200.0)
                .child(col().key("left").size(150.0, 200.0).scroll(ScrollSpec::default()).child(el().w_full().h(800.0)))
                .child(col().key("right").size(150.0, 200.0).scroll(ScrollSpec::default()).child(el().w_full().h(800.0)))
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let left = node_id(&rt, "left");
    let right = node_id(&rt, "right");

    // Mid-slop stop_scroll clears touch_scroll; moving past slop still starts panning left.
    rt.touch(1, TouchPhase::Started, 75.0, 150.0, 0.0);
    rt.update(|_, tx| tx.stop_scroll("left"));
    rt.frame(FRAME);
    assert!(rt.pointer.touch_scroll().is_none());
    rt.touch(1, TouchPhase::Moved, 75.0, 100.0, 0.02);
    rt.frame(FRAME);
    assert!((rt.scroll.scrolls[&left].offset - 50.0).abs() < 1e-3);
    rt.touch(1, TouchPhase::Ended, 75.0, 100.0, 0.06);

    // Superseding an overscrolled, coasting viewport with a touch on a second viewport clamps and halts it.
    {
        let st = rt.scroll.scrolls.get_mut(&left).unwrap();
        st.offset = -24.0;
        st.mode = st.mode.to_momentum(-300.0);
    }
    *rt.pointer.touch_scroll_mut() = Some(TouchScroll::Coasting {
        id: left,
        horizontal: false,
        touch_origin: true,
        curve: StretchCurve::Touch,
    });
    assert_eq!(rt.touch_scroll_start(225.0, 100.0), Some(right));
    assert_eq!(rt.scroll.scrolls[&left].offset, 0.0);
    assert_eq!(rt.scroll.scrolls[&left].coast(), 0.0);
}

#[test]
fn horizontal_mandatory_snap_carousel_catches_mid_glide_without_click_and_resnaps_on_lift() {
    let mut rt = Runtime::new(
        0usize,
        |_: &usize, _: &mut Cx<usize>| {
            let cards = (0..4).fold(row().h_full(), |r, i| {
                r.child(
                    el().key(format!("c{i}"))
                        .size(300.0, 150.0)
                        .scroll_snap_align(ScrollSnapAlign::Start)
                        .on_press(|clicks: &mut usize| *clicks += 1),
                )
            });
            col().key("page")
                .size(300.0, 300.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col().key("strip")
                        .size(300.0, 150.0)
                        .scroll_x()
                        .scroll_snap_type(ScrollSnapType::x_mandatory())
                        .child(cards),
                )
                .child(el().w_full().h(800.0))
        },
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let page = node_id(&rt, "page");
    let strip = node_id(&rt, "strip");

    // Flick the carousel into a fast mandatory snap glide.
    rt.touch(1, TouchPhase::Started, 250.0, 75.0, 0.0);
    for i in 1..=4 {
        rt.touch(1, TouchPhase::Moved, 250.0 - 25.0 * i as f32, 75.0, i as f64 * 0.01);
    }
    rt.touch(1, TouchPhase::Ended, 150.0, 75.0, 0.045);
    assert!(rt.pointer.touch_scroll().is_none(), "snap fling hands off to XMotion::Glide");
    rt.frame(FRAME);
    assert!(matches!(
        rt.scroll.scrolls[&strip].x.motion,
        XMotion::Glide { v, snap: true, .. } if v.abs() >= CATCH_MOMENTUM_VEL
    ));

    // Landing mid-glide catches and holds the carousel without clicking a card.
    let caught_x = rt.scroll.scrolls[&strip].x.offset;
    assert!((caught_x - (caught_x / 300.0).round() * 300.0).abs() > 10.0, "expected mid-card offset, got {caught_x}");
    rt.touch(2, TouchPhase::Started, 150.0, 75.0, 0.10);
    assert!(matches!(
        rt.pointer.touch_scroll(),
        Some(TouchScroll::Held { id, horizontal: true, .. }) if id == strip
    ));
    assert_eq!(rt.scroll.scrolls[&strip].x.motion, XMotion::Rest);
    rt.frame(FRAME);
    assert!((rt.scroll.scrolls[&strip].x.offset - caught_x).abs() < 1e-6);

    // Lifting suppresses the click and re-snaps cleanly onto a card boundary.
    rt.touch(2, TouchPhase::Ended, 150.0, 75.0, 0.14);
    settle(&mut rt, 180);
    assert_eq!(rt.state, 0);
    let settled_x = rt.scroll.scrolls[&strip].x.offset;
    assert!((settled_x - (settled_x / 300.0).round() * 300.0).abs() < 1e-3, "got {settled_x}");
    assert!(rt.pointer.touch_scroll().is_none());

    // Sub-threshold tap on a slow snap glide still clicks and re-snaps instead of freezing mid-card.
    {
        let st = rt.scroll.scrolls.get_mut(&strip).unwrap();
        st.x.offset = 100.0;
        st.x.motion = XMotion::Glide { v: 40.0, aim: 300.0, direct: false, snap: true };
    }
    rt.touch(3, TouchPhase::Started, 150.0, 75.0, 2.0);
    rt.touch(3, TouchPhase::Ended, 150.0, 75.0, 2.02);
    settle(&mut rt, 180);
    assert_eq!(rt.state, 1);
    assert_eq!(rt.scroll.scrolls[&strip].x.offset, 0.0);

    // Vertical snap glide velocity is also reported by touch_scroll_start.
    {
        let st = rt.scroll.scrolls.get_mut(&page).unwrap();
        st.offset = 100.0;
        st.mode = st.mode.to_glide_with(500.0, GlideTo::Snap(600.0), false);
    }
    let start = rt.core_mut().touch_scroll_start(150.0, 220.0);
    assert_eq!(start.caught, Some(CaughtScroll { id: page, horizontal: false, velocity: 500.0 }));
}

#[test]
fn non_finite_touch_pan_and_fling_velocities_never_poison_scroll_state() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col().key("vp")
                .size(300.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .overscroll_behavior(OverscrollBehavior::None)
                .child(el().w_full().h(800.0))
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let vp = node_id(&rt, "vp");

    let v = rt.touch_scroll_start(150.0, 100.0);
    assert_eq!(rt.touch_scroll_pan(150.0, 100.0, false, v), (Some(vp), false));
    rt.touch_scroll_move(vp, -100.0);
    assert_eq!(rt.scroll.scrolls[&vp].offset, 100.0);

    for bad_d in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        rt.touch_scroll_move(vp, bad_d);
        assert_eq!(rt.scroll.scrolls[&vp].offset, 100.0);
    }

    *rt.pointer.touch_scroll_mut() = Some(TouchScroll::Dragging {
        id: vp,
        origin: f64::NAN,
        horizontal: false,
        curve: StretchCurve::Touch,
    });
    rt.touch_scroll_move(vp, -20.0);
    assert_eq!(rt.scroll.scrolls[&vp].offset, 100.0);

    for bad_v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        *rt.pointer.touch_scroll_mut() = Some(TouchScroll::Dragging {
            id: vp,
            origin: 100.0,
            horizontal: false,
            curve: StretchCurve::Touch,
        });
        rt.touch_scroll_end(Some(vp), bad_v);
        assert_eq!(rt.scroll.scrolls[&vp].coast(), 0.0);
        assert!(rt.scroll.scrolls[&vp].offset.is_finite());
    }

    // Fling against a negative max clamps max to 0.0 without panicking.
    {
        let st = rt.scroll.scrolls.get_mut(&vp).unwrap();
        st.offset = 0.0;
        st.max = -5.0;
    }
    *rt.pointer.touch_scroll_mut() = Some(TouchScroll::Dragging {
        id: vp,
        origin: 0.0,
        horizontal: false,
        curve: StretchCurve::Touch,
    });
    rt.touch_scroll_end(Some(vp), -500.0);
    assert!(rt.pointer.touch_scroll().is_none());

    // Hold and Coast sanitize corrupted offsets, bounds, and velocities on both curves.
    for curve in [StretchCurve::Touch, StretchCurve::HostTrackpad] {
        {
            let st = rt.scroll.scrolls.get_mut(&vp).unwrap();
            st.offset = f64::NAN;
            st.max = f64::NAN;
        }
        *rt.pointer.touch_scroll_mut() = Some(TouchScroll::Held {
            id: vp,
            origin: 0.0,
            horizontal: false,
            curve,
        });
        let _ = rt.core_mut().step_touch_scroll(vp, f64::INFINITY, 1.0 / 60.0, false);
        assert_eq!(rt.scroll.scrolls[&vp].offset, 0.0);
        assert_eq!(rt.scroll.scrolls[&vp].max, 0.0);

        {
            let st = rt.scroll.scrolls.get_mut(&vp).unwrap();
            st.offset = f64::INFINITY;
            st.max = -10.0;
            st.mode = st.mode.to_momentum(f32::NAN);
        }
        *rt.pointer.touch_scroll_mut() = Some(TouchScroll::Coasting {
            id: vp,
            horizontal: false,
            touch_origin: true,
            curve,
        });
        let _ = rt.core_mut().step_touch_scroll(vp, f64::NAN, 1.0 / 60.0, false);
        assert!(rt.scroll.scrolls[&vp].offset.is_finite());
        assert_eq!(rt.scroll.scrolls[&vp].max, 0.0);
        assert!(rt.scroll.scrolls[&vp].coast().is_finite());
    }

    // Snap-enabled viewports sanitize stored axis max and offset before snap_at_rest /
    // start_snap_fling_with_stop (including StopAcross) so NaN or negative max never panics.
    for (overscroll, horizontal, vel) in [
        (OverscrollBehavior::Auto, false, 0.0),
        (OverscrollBehavior::None, false, -500.0),
        (OverscrollBehavior::Auto, true, 0.0),
        (OverscrollBehavior::None, true, -500.0),
    ] {
        let mut srt = Runtime::new(
            (overscroll, horizontal),
            |&(overscroll, horizontal): &(OverscrollBehavior, bool), _: &mut Cx<_>| {
                if horizontal {
                    col().key("svp").size(300.0, 200.0).scroll_x().always_bounce_x(true)
                        .overscroll_behavior(overscroll).scroll_snap_type(ScrollSnapType::x_mandatory())
                        .child(row().h_full().child(el().size(600.0, 200.0).scroll_snap_align(ScrollSnapAlign::Start)))
                } else {
                    col().key("svp").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).always_bounce_y(true)
                        .overscroll_behavior(overscroll).scroll_snap_type(ScrollSnapType::y_mandatory())
                        .child(el().size(300.0, 600.0).scroll_snap_align(ScrollSnapAlign::Start))
                }
            },
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        srt.frame(0.0);
        let svp = node_id(&srt, "svp");
        for bad_max in [f64::NAN, -1e-5, -5.0, f64::INFINITY, f64::NEG_INFINITY] {
            for bad_off in [0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                {
                    let st = srt.scroll.scrolls.get_mut(&svp).unwrap();
                    if horizontal { st.x.max = bad_max; st.x.offset = bad_off; } else { st.max = bad_max; st.offset = bad_off; }
                }
                *srt.pointer.touch_scroll_mut() = Some(TouchScroll::Dragging {
                    id: svp, origin: 0.0, horizontal, curve: StretchCurve::Touch,
                });
                srt.touch_scroll_end(Some(svp), vel);
                let st = &srt.scroll.scrolls[&svp];
                let (off, max) = if horizontal { (st.x.offset, st.x.max) } else { (st.offset, st.max) };
                assert_eq!(max, 0.0);
                assert_eq!(off, 0.0);
            }
        }
        if horizontal && overscroll == OverscrollBehavior::Auto {
            {
                let st = srt.scroll.scrolls.get_mut(&svp).unwrap();
                st.x.max = f64::NAN;
                st.x.offset = f64::NAN;
                st.x.motion = XMotion::Glide { v: 40.0, aim: 300.0, direct: false, snap: true };
            }
            *srt.pointer.touch_scroll_mut() = None;
            let _ = srt.core_mut().touch_scroll_start(150.0, 100.0);
            assert_eq!(srt.scroll.scrolls[&svp].x.max, 0.0);
            assert_eq!(srt.scroll.scrolls[&svp].x.offset, 0.0);
        }
    }
}

#[test]
fn slow_horizontal_coast_transfers_ownership_to_caught_vertical_snap_glide() {
    let mut rt = Runtime::new(
        0usize,
        |_: &usize, _: &mut Cx<usize>| {
            let cards = (0..4).fold(row().h_full(), |r, i| {
                r.child(el().key(format!("c{i}")).size(300.0, 300.0).on_press(|clicks: &mut usize| *clicks += 1))
            });
            col().key("page")
                .size(300.0, 300.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_snap_type(ScrollSnapType::y_mandatory())
                .child(col().key("strip").size(300.0, 300.0).scroll_snap_align(ScrollSnapAlign::Start).scroll_x().child(cards))
                .child(el().key("p1").size(300.0, 300.0).scroll_snap_align(ScrollSnapAlign::Start))
                .child(el().key("p2").size(300.0, 300.0).scroll_snap_align(ScrollSnapAlign::Start))
        },
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let page = node_id(&rt, "page");
    let strip = node_id(&rt, "strip");
    assert!(rt.scroll.scrolls[&strip].x.max > 0.0);
    assert!(rt.scroll.scrolls[&page].max > 0.0);

    let arm = |rt: &mut Runtime<usize>| {
        {
            let st = rt.scroll.scrolls.get_mut(&strip).unwrap();
            st.x.offset = -0.25;
            st.x.set_coast(40.0);
        }
        *rt.pointer.touch_scroll_mut() = Some(TouchScroll::Coasting {
            id: strip, horizontal: true, touch_origin: true, curve: StretchCurve::Touch,
        });
        let st = rt.scroll.scrolls.get_mut(&page).unwrap();
        st.offset = 100.0;
        st.mode = st.mode.to_glide_with(500.0, GlideTo::Snap(300.0), false);
    };

    arm(&mut rt);
    let start = rt.core_mut().touch_scroll_start(150.0, 75.0);
    assert_eq!(start.vertical, Some(page));
    assert_eq!(start.caught, Some(CaughtScroll { id: page, horizontal: false, velocity: 500.0 }));
    assert!(matches!(rt.pointer.touch_scroll(), Some(TouchScroll::Held { id, horizontal: false, .. }) if id == page));
    assert_eq!(rt.scroll.scrolls[&strip].x.offset, 0.0);
    assert_eq!(rt.scroll.scrolls[&strip].x.motion, XMotion::Rest);
    assert_eq!(rt.scroll.scrolls[&page].coast(), 0.0);
    assert!(!matches!(rt.scroll.scrolls[&page].mode, ScrollMode::Glide { .. }));

    // Full touch down holds the vertical glide (suppressing card press) and re-snaps on lift.
    arm(&mut rt);
    rt.touch(1, TouchPhase::Started, 150.0, 75.0, 0.10);
    assert!(matches!(rt.pointer.touch_scroll(), Some(TouchScroll::Held { id, horizontal: false, .. }) if id == page));
    assert_eq!(rt.scroll.scrolls[&strip].x.offset, 0.0);
    assert_eq!(rt.scroll.scrolls[&strip].x.motion, XMotion::Rest);
    assert!(!matches!(rt.scroll.scrolls[&page].mode, ScrollMode::Glide { .. }));
    rt.frame(FRAME);
    assert!((rt.scroll.scrolls[&page].offset - 100.0).abs() < 1e-6);
    rt.touch(1, TouchPhase::Ended, 150.0, 75.0, 0.14);
    settle(&mut rt, 180);
    assert_eq!(rt.state, 0);
    assert!(rt.scroll.scrolls[&page].offset.abs() < 1e-3, "got {}", rt.scroll.scrolls[&page].offset);
    assert!(rt.pointer.touch_scroll().is_none());
}
