use std::cell::RefCell;
use std::rc::Rc;

use crate::runtime::TouchPhase;
use crate::runtime::scroll::touch::rubber_band;
use crate::{
    Cx, El, Env, OverscrollBehavior, Runtime, ScrollPos, ScrollSource, ScrollSpec, WheelEvent, col,
    el, memo, row,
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
