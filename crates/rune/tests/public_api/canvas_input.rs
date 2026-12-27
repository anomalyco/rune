use rune::{Cx, El, Env, GesturePhase, MagnifyEvent, MagnifyHandler, Mods, Runtime, WheelEvent, col, el, row};

#[test]
fn wheel_event_momentum_builder_sets_and_clears_flag_alongside_other_builders() {
    let base = WheelEvent::new(3.0, -4.0);
    assert!(!base.momentum);
    assert!(!base.precise);
    assert!(!base.notch);
    assert!(!base.touch);
    assert_eq!(base.ticks, None);
    assert_eq!(base.ticks_x, None);
    assert_eq!(base.unrouted_dy, None);
    assert!(!base.page);
    assert_eq!(base.time, None);

    let mods = Mods { shift: true, cmd: true, ..Mods::default() };
    let built = WheelEvent::new(3.0, -4.0)
        .at(12.0, 34.0)
        .mods(mods)
        .phase(GesturePhase::Moved)
        .momentum(true)
        .precise(true)
        .notch(true)
        .touch(true)
        .ticks(Some(-1.5))
        .ticks_x(Some(2.5))
        .unrouted_dy(Some(-150.0))
        .page(true)
        .time(Some(0.125));

    assert_eq!((built.dx, built.dy), (3.0, -4.0));
    assert_eq!((built.x, built.y), (12.0, 34.0));
    assert_eq!(built.mods, mods);
    assert_eq!(built.phase, GesturePhase::Moved);
    assert!(built.momentum);
    assert!(built.precise);
    assert!(built.notch);
    assert!(built.touch);
    assert_eq!(built.ticks, Some(-1.5));
    assert_eq!(built.ticks_x, Some(2.5));
    assert_eq!(built.unrouted_dy, Some(-150.0));
    assert!(built.page);
    assert_eq!(built.time, Some(0.125));

    assert!(!built.momentum(false).momentum);
    assert_eq!(built.ticks(None).ticks, None);
    assert_eq!(built.ticks_x(None).ticks_x, None);
    assert_eq!(built.unrouted_dy(None).unrouted_dy, None);
    assert!(!built.page(false).page);
    assert_eq!(built.time(None).time, None);
}

#[test]
fn wheel_event_momentum_builder_reaches_on_wheel_handlers() {
    struct Camera {
        user_scrolled: bool,
        zoom: f32,
        seen: Vec<(GesturePhase, bool, f32)>,
    }

    fn view(_: &Camera, _: &mut Cx<Camera>) -> El {
        el().size(200.0, 200.0).on_wheel(|cam: &mut Camera, ev: WheelEvent, _| {
            cam.seen.push((ev.phase, ev.momentum, ev.dy));
            if !ev.momentum {
                cam.user_scrolled = true;
                cam.zoom += ev.dy;
                true
            } else if cam.user_scrolled {
                cam.zoom += ev.dy;
                true
            } else {
                false
            }
        })
    }

    let mut rt = Runtime::new(
        Camera { user_scrolled: false, zoom: 0.0, seen: Vec::new() },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Standalone momentum before any direct scroll is observed with momentum == true and ignored.
    rt.wheel_event(
        WheelEvent::new(0.0, -4.0).at(50.0, 50.0).phase(GesturePhase::Moved).momentum(true),
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.zoom, 0.0);
    assert_eq!(rt.state.seen, vec![(GesturePhase::Moved, true, -4.0)]);

    // Direct scroll followed by explicit momentum continues the camera zoom.
    rt.wheel_event(
        WheelEvent::new(0.0, -10.0).at(50.0, 50.0).phase(GesturePhase::Began).precise(true),
    );
    rt.wheel_event(
        WheelEvent::new(0.0, 0.0).at(50.0, 50.0).phase(GesturePhase::Ended).precise(true),
    );
    rt.frame(0.2); // Past MOMENTUM_GAP so momentum comes solely from the builder flag.
    rt.wheel_event(
        WheelEvent::new(0.0, -6.0)
            .at(50.0, 50.0)
            .phase(GesturePhase::Moved)
            .momentum(true)
            .precise(true),
    );
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.zoom, -16.0);
    assert_eq!(rt.state.seen.last(), Some(&(GesturePhase::Moved, true, -6.0)));
}

#[test]
fn magnify_event_wheel_builder_sets_flag_and_hit_tests_fresh_per_event() {
    let base = MagnifyEvent::new(0.2);
    assert!(!base.wheel);
    assert_eq!(base.ticks, None);
    let built = base.at(15.0, 25.0).phase(GesturePhase::Began).wheel(true);
    assert_eq!(built.delta, 0.2);
    assert_eq!((built.x, built.y), (15.0, 25.0));
    assert_eq!(built.phase, GesturePhase::Began);
    assert!(built.wheel);
    assert!(!built.wheel(false).wheel);

    struct Two {
        left: Vec<bool>,
        right: Vec<bool>,
    }

    fn view(_: &Two, _: &mut Cx<Two>) -> El {
        row().size(200.0, 100.0).children([
            el().size(100.0, 100.0).on_magnify(|s: &mut Two, ev: MagnifyEvent, _| {
                s.left.push(ev.wheel);
                true
            }),
            el().size(100.0, 100.0).on_magnify(|s: &mut Two, ev: MagnifyEvent, _| {
                s.right.push(ev.wheel);
                true
            }),
        ])
    }

    let mut rt = Runtime::new(Two { left: Vec::new(), right: Vec::new() }, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Wheel-origin magnify events hit-test fresh each time rather than locking on Began.
    rt.magnify_event(MagnifyEvent::new(0.2).at(50.0, 50.0).phase(GesturePhase::Began).wheel(true));
    rt.magnify_event(MagnifyEvent::new(0.2).at(150.0, 50.0).phase(GesturePhase::Moved).wheel(true));
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.left, vec![true]);
    assert_eq!(rt.state.right, vec![true]);
}

#[test]
fn wheel_event_metadata_reaches_on_wheel_and_on_wheel_any_unchanged() {
    use std::cell::RefCell;
    use std::rc::Rc;

    struct S {
        seen: Vec<(f32, f32, Option<f32>, Option<f32>, Option<f32>, bool)>,
        any_seen: Rc<RefCell<Vec<(Option<f32>, Option<f32>, Option<f32>, bool)>>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let any_seen = s.any_seen.clone();
        el().size(200.0, 200.0)
            .on_wheel(|st: &mut S, ev: WheelEvent, _| {
                st.seen.push((ev.dx, ev.dy, ev.ticks, ev.ticks_x, ev.unrouted_dy, ev.page));
                true
            })
            .child(el().size(100.0, 100.0).on_wheel_any(move |ev: WheelEvent, _| {
                any_seen.borrow_mut().push((ev.ticks, ev.ticks_x, ev.unrouted_dy, ev.page));
                false
            }))
    }
    let any_seen = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        S { seen: Vec::new(), any_seen: any_seen.clone() },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let shift = Mods { shift: true, ..Mods::default() };
    rt.wheel_event(
        WheelEvent::new(-100.0, 0.0)
            .at(50.0, 50.0)
            .mods(shift)
            .ticks(Some(-1.0))
            .ticks_x(Some(0.0))
            .unrouted_dy(Some(-100.0))
            .page(false),
    );
    // Advance past WHEEL_IDLE (0.1 s) so the consuming parent releases its unphased gesture lock
    // and the next same-modifier wheel event bubbles from the child `on_wheel_any` again.
    rt.frame(0.2);
    rt.wheel_event(
        WheelEvent::new(-350.0, 0.0)
            .at(50.0, 50.0)
            .mods(shift)
            .ticks(Some(-1.0))
            .ticks_x(Some(0.0))
            .unrouted_dy(Some(-175.0))
            .page(true),
    );
    rt.frame(0.2);
    rt.wheel_event(
        WheelEvent::new(-350.0, 0.0)
            .at(50.0, 50.0)
            .ticks(Some(0.0))
            .ticks_x(Some(-1.0))
            .page(true),
    );
    rt.frame(0.2);
    rt.wheel_event(WheelEvent::new(0.0, -12.0).at(50.0, 50.0).precise(true));
    rt.frame(1.0 / 60.0);

    assert_eq!(
        rt.state.seen,
        vec![
            (-100.0, 0.0, Some(-1.0), Some(0.0), Some(-100.0), false),
            (-350.0, 0.0, Some(-1.0), Some(0.0), Some(-175.0), true),
            (-350.0, 0.0, Some(0.0), Some(-1.0), None, true),
            (0.0, -12.0, None, None, None, false),
        ],
    );
    assert_eq!(
        *any_seen.borrow(),
        vec![
            (Some(-1.0), Some(0.0), Some(-100.0), false),
            (Some(-1.0), Some(0.0), Some(-175.0), true),
            (Some(0.0), Some(-1.0), None, true),
            (None, None, None, false),
        ],
    );
}

#[test]
fn magnify_event_ticks_builder_and_delivery_to_all_magnify_handlers() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let base = MagnifyEvent::new(0.2);
    assert_eq!(base.ticks, None);
    for ticks in [Some(1.0), Some(-2.0), Some(0.125), None] {
        assert_eq!(base.wheel(true).ticks(ticks).ticks, ticks);
    }

    type Seen = Vec<(f32, f32, bool, Option<f32>)>;
    struct S {
        on_magnify: Seen,
        handler: Seen,
        chained: Seen,
        any_seen: Rc<RefCell<Seen>>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let any_seen = s.any_seen.clone();
        col().size(200.0, 200.0)
            .on_magnify(|st: &mut S, ev: MagnifyEvent, _| {
                st.on_magnify.push((ev.x, ev.y, ev.wheel, ev.ticks));
                true
            })
            .child(
                col().size(140.0, 140.0).ml(20.0).mt(30.0)
                    .on_magnify_handler(MagnifyHandler::new(|st: &mut S, ev: MagnifyEvent, _| {
                        st.handler.push((ev.x, ev.y, ev.wheel, ev.ticks));
                        false
                    }))
                    .chain_on_magnify_handler(MagnifyHandler::new(|st: &mut S, ev: MagnifyEvent, _| {
                        st.chained.push((ev.x, ev.y, ev.wheel, ev.ticks));
                        false
                    }))
                    .child(el().size(80.0, 80.0).ml(10.0).mt(15.0).on_magnify_any(move |ev: MagnifyEvent, _| {
                        any_seen.borrow_mut().push((ev.x, ev.y, ev.wheel, ev.ticks));
                        false
                    })),
            )
    }

    let any_seen = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        S { on_magnify: Vec::new(), handler: Vec::new(), chained: Vec::new(), any_seen: any_seen.clone() },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let cases = [
        (true, Some(1.0)),
        (true, Some(-2.0)),
        (true, Some(0.125)),
        (true, None),
        (false, None),
    ];
    for (wheel, ticks) in cases {
        rt.magnify_event(MagnifyEvent::new(0.2).at(70.0, 80.0).wheel(wheel).ticks(ticks));
    }
    rt.frame(1.0 / 60.0);

    let expect = |lx: f32, ly: f32| -> Seen {
        cases.into_iter().map(|(w, t)| (lx, ly, w, t)).collect()
    };
    assert_eq!(*any_seen.borrow(), expect(40.0, 35.0));
    assert_eq!(rt.state.handler, expect(50.0, 50.0));
    assert_eq!(rt.state.chained, expect(50.0, 50.0));
    assert_eq!(rt.state.on_magnify, expect(70.0, 80.0));
}

#[test]
fn wheel_event_inverted_and_cx_natural_scrolling_round_trip() {
    use std::cell::RefCell;
    use std::rc::Rc;

    assert_eq!(WheelEvent::new(0.0, -8.0).inverted, None);
    assert_eq!(WheelEvent::new(0.0, -8.0).inverted(Some(true)).inverted, Some(true));
    assert_eq!(WheelEvent::new(0.0, -8.0).inverted(Some(false)).inverted, Some(false));

    struct S {
        seen: Vec<(f32, Option<bool>)>,
        any_seen: Rc<RefCell<Vec<Option<bool>>>>,
        prefs: Rc<RefCell<Vec<Option<bool>>>>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.prefs.borrow_mut().push(cx.natural_scrolling());
        let any_seen = s.any_seen.clone();
        el().size(200.0, 200.0)
            .on_wheel(|st: &mut S, ev: WheelEvent, _| {
                st.seen.push((ev.dy, ev.inverted));
                true
            })
            .child(el().size(100.0, 100.0).on_wheel_any(move |ev: WheelEvent, _| {
                any_seen.borrow_mut().push(ev.inverted);
                false
            }))
    }
    let any_seen = Rc::new(RefCell::new(Vec::new()));
    let prefs = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        S { seen: Vec::new(), any_seen: any_seen.clone(), prefs: prefs.clone() },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    assert_eq!(rt.natural_scrolling(), None);
    rt.frame(0.0);
    assert_eq!(*prefs.borrow(), vec![None]);

    rt.set_natural_scrolling(Some(true));
    assert_eq!(rt.natural_scrolling(), Some(true));
    rt.frame(1.0 / 60.0);
    rt.set_natural_scrolling(Some(false));
    rt.frame(1.0 / 60.0);
    assert_eq!(*prefs.borrow(), vec![None, Some(true), Some(false)]);

    for inv in [Some(true), Some(false), None] {
        rt.wheel_event(WheelEvent::new(0.0, -12.0).at(50.0, 50.0).precise(true).inverted(inv));
        rt.frame(0.2);
    }
    assert_eq!(rt.state.seen, vec![(-12.0, Some(true)), (-12.0, Some(false)), (-12.0, None)]);
    assert_eq!(*any_seen.borrow(), vec![Some(true), Some(false), None]);
}

#[test]
fn wheel_event_explicit_momentum_overrides_gap_both_ways() {
    fn view(_: &Vec<bool>, _: &mut Cx<Vec<bool>>) -> El {
        el().size(200.0, 200.0).on_wheel(|seen: &mut Vec<bool>, ev: WheelEvent, _| {
            seen.push(ev.momentum);
            true
        })
    }

    let run = |gap: f64, second_momentum: Option<bool>| -> Vec<bool> {
        let mut rt = Runtime::new(Vec::new(), view, (200.0, 200.0), Env::new(false, 1.0));
        rt.set_trackpad_momentum(false);
        rt.frame(0.1);
        rt.pointer_move(100.0, 100.0);
        let make = |phase: GesturePhase, m: Option<bool>| {
            let ev = WheelEvent::new(-20.0, 0.0).at(100.0, 100.0).precise(true).phase(phase);
            match m {
                Some(flag) => ev.momentum(flag),
                None => ev,
            }
        };
        for phase in [GesturePhase::Began, GesturePhase::Moved, GesturePhase::Ended] {
            rt.wheel_event(make(phase, Some(false)));
            rt.frame(0.008);
        }
        rt.frame(gap);
        rt.state.clear();
        for phase in [GesturePhase::Began, GesturePhase::Moved] {
            rt.wheel_event(make(phase, second_momentum));
            rt.frame(0.008);
        }
        rt.state.clone()
    };

    // Late OS momentum (> 50 ms after lift) stays momentum.
    assert_eq!(run(0.12, Some(true)), vec![true, true]);
    // Quick new finger touch (< 50 ms after lift) is not misclassified as momentum.
    assert_eq!(run(0.02, Some(false)), vec![false, false]);
    // Unspecified momentum keeps the 50 ms inference fallback.
    assert_eq!(run(0.02, None), vec![true, true]);
    assert_eq!(run(0.12, None), vec![false, false]);
}
