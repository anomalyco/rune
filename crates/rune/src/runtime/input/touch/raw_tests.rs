use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::rc::Rc;
use std::time::Duration;

use super::*;
use crate::states::{StateAccess, States};
use crate::{
    Cx, Drag, El, Env, Live, MagnifyEvent, Phase, PointerEvent, PointerKind, PointerMetrics,
    PointerPress, RotateEvent, Runtime, ScrollSpec, TouchEvent, TouchHandler, TouchPhase,
    Transition, Tx, col, el,
};

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.05
}

#[test]
fn sizes_stay_within_budget_and_touch_event_helpers_work() {
    assert_eq!(size_of::<El>(), 160, "El must remain strictly 160 bytes");
    assert!(size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");

    let ev = TouchEvent::new(42, TouchPhase::Started);
    assert_eq!(ev.id, 42);
    assert_eq!(ev.phase, TouchPhase::Started);
    assert_eq!(ev.window(), PointerPress { x: 0.0, y: 0.0 });
    assert_eq!((ev.x, ev.y, ev.w, ev.h, ev.start_x, ev.start_y, ev.time), (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0));
    assert_eq!(ev.pointer_kind(), PointerKind::Touch);
    assert_eq!(ev.pointer_id(), 42);
    assert_eq!(ev.metrics(), None);

    let touch_m = PointerMetrics::new().with_pressure(0.6).with_contact_size(14.0, 10.0);
    let ev_m = ev.with_metrics(Some(touch_m));
    assert_eq!(ev_m.pointer_kind(), PointerKind::Touch);
    assert_eq!(ev_m.pointer_id(), 42);
    assert_eq!(ev_m.metrics(), Some(touch_m));

    let dirty_pen = PointerMetrics::new().with_pressure(1.5).with_tilt(120.0, -95.0).with_twist(370.0);
    let ev_pen = ev.with_pointer_kind(PointerKind::Pen).with_metrics(Some(dirty_pen));
    assert_eq!(ev_pen.pointer_kind(), PointerKind::Pen);
    assert_eq!(
        ev_pen.metrics(),
        Some(PointerMetrics::new().with_pressure(1.0).with_tilt(90.0, -90.0).with_twist(10.0))
    );

    let ev_mouse = ev_m.with_pointer_kind(PointerKind::Mouse);
    assert_eq!(ev_mouse.pointer_kind(), PointerKind::Mouse);
    assert_eq!(ev_mouse.metrics(), None);
}

#[test]
fn five_and_twelve_simultaneous_fingers_track_independently_without_ceiling() {
    #[derive(Default)]
    struct S {
        events: Vec<TouchEvent>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().w_full().h_full().child(
            el().key("canvas")
                .absolute(40.0, 20.0)
                .size(400.0, 300.0)
                .on_touch(|s: &mut S, ev: TouchEvent, _| {
                    s.events.push(ev);
                    true
                }),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (500.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.touching());

    // Start 5 simultaneous fingers at distinct positions and timestamps.
    for id in 1..=5_u64 {
        let wx = 60.0 + id as f32 * 50.0;
        let wy = 50.0 + id as f32 * 30.0;
        rt.touch(id, TouchPhase::Started, wx, wy, id as f64 * 0.01);
    }
    assert!(rt.touching(), "pending raw touches must report touching()");
    rt.frame(1.0 / 60.0);
    assert!(rt.touching(), "claimed raw touches must report touching()");
    assert_eq!(rt.state.events.len(), 5);
    for (idx, ev) in rt.state.events.iter().enumerate() {
        let id = (idx + 1) as u64;
        let wx = 60.0 + id as f32 * 50.0;
        let wy = 50.0 + id as f32 * 30.0;
        assert_eq!(ev.id, id);
        assert_eq!(ev.phase, TouchPhase::Started);
        assert!(approx(ev.window_x, wx) && approx(ev.window_y, wy));
        assert_eq!(ev.window(), PointerPress { x: wx, y: wy });
        assert!(approx(ev.x, wx - 40.0) && approx(ev.y, wy - 20.0));
        assert!(approx(ev.start_x, wx - 40.0) && approx(ev.start_y, wy - 20.0));
        assert!(approx(ev.w, 400.0) && approx(ev.h, 300.0));
        assert!((ev.time - id as f64 * 0.01).abs() < 1e-9);
    }

    // Move fingers in arbitrary order, then end #2 & #4 and cancel #3 while #1 & #5 stay down.
    rt.state.events.clear();
    for id in [5_u64, 3, 1, 4, 2] {
        rt.touch(id, TouchPhase::Moved, 80.0 + id as f32 * 50.0, 90.0 + id as f32 * 30.0, 0.2);
    }
    rt.touch(2, TouchPhase::Ended, 180.0, 150.0, 0.25);
    rt.touch(3, TouchPhase::Cancelled, 230.0, 180.0, 0.26);
    rt.touch(4, TouchPhase::Ended, 280.0, 210.0, 0.27);
    assert!(rt.touching(), "fingers 1 and 5 are still down");
    rt.frame(1.0 / 60.0);
    assert!(rt.touching());
    assert_eq!(rt.state.events.len(), 8);

    // Check preserved start_x / start_y on moved finger #3.
    let mv3 = rt.state.events.iter().find(|e| e.id == 3 && e.phase == TouchPhase::Moved).unwrap();
    assert!(approx(mv3.x, 190.0) && approx(mv3.y, 160.0));
    assert!(approx(mv3.start_x, 170.0) && approx(mv3.start_y, 120.0));
    assert_eq!(
        rt.state.events[5..].iter().map(|e| (e.id, e.phase)).collect::<Vec<_>>(),
        vec![(2, TouchPhase::Ended), (3, TouchPhase::Cancelled), (4, TouchPhase::Ended)]
    );

    // Lift remaining two fingers.
    rt.touch(1, TouchPhase::Ended, 130.0, 120.0, 0.30);
    assert!(rt.touching(), "finger 5 is still down");
    rt.touch(5, TouchPhase::Ended, 330.0, 240.0, 0.31);
    assert!(!rt.touching(), "all fingers lifted");
    rt.frame(1.0 / 60.0);

    // Verify 12 simultaneous contacts (well beyond 2 and typical 10-finger caps).
    rt.state.events.clear();
    for id in 100..112_u64 {
        let wx = 50.0 + (id - 100) as f32 * 25.0;
        rt.touch(id, TouchPhase::Started, wx, 100.0, 1.0);
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.len(), 12);
    for id in 100..112_u64 {
        rt.touch(id, TouchPhase::Ended, 50.0, 100.0, 1.1);
    }
    assert!(!rt.touching());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.iter().filter(|e| e.phase == TouchPhase::Ended).count(), 12);
}

#[test]
fn per_finger_implicit_capture_stays_on_initial_target_outside_bounds_and_across_siblings() {
    #[derive(Default)]
    struct S {
        pad_a: Vec<TouchEvent>,
        pad_b: Vec<TouchEvent>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().w_full()
            .h_full()
            .child(
                el().key("pad_a")
                    .absolute(20.0, 20.0)
                    .size(100.0, 100.0)
                    .on_touch(|s: &mut S, ev: TouchEvent, _| {
                        s.pad_a.push(ev);
                        true
                    }),
            )
            .child(
                el().key("pad_b")
                    .absolute(180.0, 20.0)
                    .size(100.0, 100.0)
                    .on_touch(|s: &mut S, ev: TouchEvent, _| {
                        s.pad_b.push(ev);
                        true
                    }),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Finger 1 & 2 start on pad_a; finger 3 starts on pad_b.
    rt.touch(1, TouchPhase::Started, 50.0, 60.0, 0.0);
    rt.touch(2, TouchPhase::Started, 70.0, 60.0, 0.01);
    rt.touch(3, TouchPhase::Started, 220.0, 80.0, 0.02);
    rt.frame(1.0 / 60.0);

    // Drag finger 1 far right over pad_b, finger 2 left to negative local X, finger 3 over pad_a.
    rt.touch(1, TouchPhase::Moved, 230.0, 150.0, 0.05);
    rt.touch(2, TouchPhase::Moved, 5.0, 10.0, 0.06);
    rt.touch(3, TouchPhase::Moved, 40.0, 50.0, 0.07);
    rt.touch(1, TouchPhase::Ended, 295.0, 190.0, 0.08);
    rt.touch(2, TouchPhase::Ended, 5.0, 10.0, 0.09);
    rt.touch(3, TouchPhase::Ended, 40.0, 50.0, 0.10);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.pad_a.iter().all(|e| e.id == 1 || e.id == 2), "pad_a only gets fingers 1 & 2");
    assert!(rt.state.pad_b.iter().all(|e| e.id == 3), "pad_b only gets finger 3");

    let f1_move = rt.state.pad_a.iter().find(|e| e.id == 1 && e.phase == TouchPhase::Moved).unwrap();
    assert!(approx(f1_move.x, 210.0) && approx(f1_move.y, 130.0), "outside > w, h");
    assert!(approx(f1_move.start_x, 30.0) && approx(f1_move.start_y, 40.0));

    let f2_move = rt.state.pad_a.iter().find(|e| e.id == 2 && e.phase == TouchPhase::Moved).unwrap();
    assert!(approx(f2_move.x, -15.0) && approx(f2_move.y, -10.0), "negative local coords");

    let f3_move = rt.state.pad_b.iter().find(|e| e.id == 3 && e.phase == TouchPhase::Moved).unwrap();
    assert!(approx(f3_move.x, -140.0) && approx(f3_move.y, 30.0));
}

#[test]
fn bubbling_and_declined_fallthrough_to_press_drag_scroll_and_pinch() {
    #[derive(Default)]
    struct S {
        claim_child: bool,
        claim_parent: bool,
        child_events: Vec<TouchEvent>,
        parent_events: Vec<TouchEvent>,
        taps: usize,
        magnify_deltas: Vec<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let cc = s.claim_child;
        let cp = s.claim_parent;
        el().w_full().h_full().child(
            el().key("parent")
                .absolute(20.0, 20.0)
                .size(260.0, 260.0)
                .on_magnify(|s: &mut S, ev: MagnifyEvent, _| {
                    if ev.delta != 0.0 {
                        s.magnify_deltas.push(ev.delta);
                    }
                    true
                })
                .on_touch(move |s: &mut S, ev: TouchEvent, _| {
                    s.parent_events.push(ev);
                    cp
                })
                .child(
                    el().key("child")
                        .absolute(30.0, 40.0)
                        .size(200.0, 180.0)
                        .on_press(|s: &mut S| s.taps += 1)
                        .on_touch(move |s: &mut S, ev: TouchEvent, tx| {
                            if !cc {
                                // Speculative flag must be retracted on false return.
                                tx.live_only();
                            }
                            s.child_events.push(ev);
                            cc
                        }),
                ),
        )
    }

    // 1. Child claims: parent never sees the contact, and tap is suppressed.
    let mut rt = Runtime::new(S { claim_child: true, claim_parent: true, ..S::default() }, view, (320.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 80.0, 90.0, 0.0);
    rt.touch(1, TouchPhase::Ended, 80.0, 90.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.child_events.len(), 2);
    assert!(rt.state.parent_events.is_empty());
    assert_eq!(rt.state.taps, 0);

    // 2. Child declines, parent claims in parent's own local coords; tap is suppressed.
    let mut rt2 = Runtime::new(S { claim_child: false, claim_parent: true, ..S::default() }, view, (320.0, 320.0), Env::new(true, 1.0));
    rt2.frame(0.0);
    rt2.touch(1, TouchPhase::Started, 80.0, 90.0, 0.0);
    rt2.touch(1, TouchPhase::Ended, 80.0, 90.0, 0.02);
    rt2.frame(1.0 / 60.0);
    assert_eq!(rt2.state.child_events.len(), 1, "child only saw Started");
    assert_eq!(rt2.state.parent_events.len(), 2, "parent claimed Started & received Ended");
    assert!(approx(rt2.state.child_events[0].x, 30.0) && approx(rt2.state.child_events[0].y, 30.0));
    assert!(approx(rt2.state.parent_events[0].x, 60.0) && approx(rt2.state.parent_events[0].y, 70.0));
    assert_eq!(rt2.state.taps, 0);

    // 3. Both decline (same-frame batch): falls through to on_press tap in the very same frame.
    let mut rt3 = Runtime::new(S::default(), view, (320.0, 320.0), Env::new(true, 1.0));
    rt3.frame(0.0);
    rt3.touch(1, TouchPhase::Started, 80.0, 90.0, 0.0);
    rt3.touch(1, TouchPhase::Ended, 80.0, 90.0, 0.02);
    rt3.frame(1.0 / 60.0);
    assert_eq!(rt3.state.taps, 1, "declined touch tap fires on the first frame");

    // 4. Both decline (two fingers, same-frame batch): falls through to built-in 2-finger pinch.
    rt3.touch(10, TouchPhase::Started, 80.0, 120.0, 0.1);
    rt3.touch(11, TouchPhase::Started, 160.0, 120.0, 0.11);
    rt3.touch(11, TouchPhase::Moved, 220.0, 120.0, 0.12);
    rt3.touch(11, TouchPhase::Ended, 220.0, 120.0, 0.13);
    rt3.touch(10, TouchPhase::Ended, 80.0, 120.0, 0.14);
    rt3.frame(1.0 / 60.0);
    assert!(rt3.state.magnify_deltas.iter().any(|&d| d > 0.0), "declined 2-finger pinch reaches on_magnify");

    // 5. Declined multi-frame pan falls through to TouchScroll.
    #[derive(Default)]
    struct Sc { declined: usize }
    fn sc_view(_: &Sc, _: &mut Cx<Sc>) -> El {
        let rows = (0..20).fold(col().w_full(), |c, i| {
            c.child(el().key(format!("r{i}")).w_full().h(40.0).on_touch(|s: &mut Sc, _, _| {
                s.declined += 1;
                false
            }))
        });
        col().key("list").size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(rows)
    }
    let mut rts = Runtime::new(Sc::default(), sc_view, (200.0, 200.0), Env::new(true, 1.0));
    rts.frame(0.0);
    let list_id = rts.tree.nodes.iter().find(|n| n.key.as_deref() == Some("list")).unwrap().id;
    rts.touch(1, TouchPhase::Started, 100.0, 150.0, 0.0);
    rts.frame(1.0 / 60.0);
    assert!(rts.touching(), "declined finger stays touching via TouchState");
    rts.touch(1, TouchPhase::Moved, 100.0, 60.0, 0.02);
    rts.touch(1, TouchPhase::Ended, 100.0, 60.0, 0.04);
    rts.frame(1.0 / 60.0);
    assert!(!rts.touching());
    assert_eq!(rts.state.declined, 1);
    assert!(rts.scroll.scrolls[&list_id].offset > 30.0, "scroll view panned: {}", rts.scroll.scrolls[&list_id].offset);
}

#[test]
fn claimed_fingers_coexist_with_simultaneous_builtin_tap_drag_and_two_finger_pinch_rotate() {
    #[derive(Default)]
    struct S {
        pad: Vec<(u64, TouchPhase)>,
        taps: usize,
        drags: Vec<Phase>,
        zoom: f32,
        angle: f32,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().w_full()
            .h_full()
            .child(
                el().key("pad")
                    .absolute(0.0, 0.0)
                    .size(120.0, 300.0)
                    .on_touch(|s: &mut S, ev: TouchEvent, _| {
                        s.pad.push((ev.id, ev.phase));
                        true
                    }),
            )
            .child(
                el().key("btn")
                    .absolute(140.0, 0.0)
                    .size(80.0, 60.0)
                    .on_press(|s: &mut S| s.taps += 1),
            )
            .child(
                el().key("slider")
                    .absolute(140.0, 70.0)
                    .size(120.0, 40.0)
                    .on_drag(|s: &mut S, d: &mut Drag, _| s.drags.push(d.phase)),
            )
            .child(
                el().key("chart")
                    .absolute(140.0, 120.0)
                    .size(220.0, 180.0)
                    .on_magnify(|s: &mut S, ev: MagnifyEvent, _| {
                        s.zoom += ev.delta;
                        true
                    })
                    .on_rotate(|s: &mut S, ev: RotateEvent, _| {
                        s.angle += ev.degrees;
                        true
                    }),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Hold 3 fingers on pad.
    rt.touch(1, TouchPhase::Started, 30.0, 40.0, 0.0);
    rt.touch(2, TouchPhase::Started, 60.0, 100.0, 0.01);
    rt.touch(3, TouchPhase::Started, 90.0, 200.0, 0.02);
    rt.frame(1.0 / 60.0);

    // While fingers 1..=3 are held, tap btn with finger 4.
    rt.touch(4, TouchPhase::Started, 180.0, 30.0, 0.05);
    rt.touch(4, TouchPhase::Ended, 180.0, 30.0, 0.06);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, 1);

    // While fingers 1..=3 are STILL held, do a 2-finger pinch on chart (emits TouchEffect::CancelPointer!).
    rt.touch(5, TouchPhase::Started, 200.0, 210.0, 0.10);
    rt.touch(6, TouchPhase::Started, 280.0, 210.0, 0.11);
    rt.touch(6, TouchPhase::Moved, 330.0, 210.0, 0.12);
    rt.touch(6, TouchPhase::Ended, 330.0, 210.0, 0.13);
    rt.touch(5, TouchPhase::Ended, 200.0, 210.0, 0.14);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.zoom > 0.1, "chart zoomed: {}", rt.state.zoom);
    assert!(
        !rt.state.pad.iter().any(|(_, p)| *p == TouchPhase::Cancelled),
        "TouchEffect::CancelPointer during pinch must NOT cancel unrelated on_touch fingers"
    );

    // Fingers 1..=3 still receive Moved and Ended cleanly.
    rt.touch(1, TouchPhase::Moved, 40.0, 50.0, 0.20);
    rt.touch(2, TouchPhase::Ended, 60.0, 100.0, 0.21);
    rt.touch(3, TouchPhase::Ended, 90.0, 200.0, 0.22);
    rt.touch(1, TouchPhase::Ended, 40.0, 50.0, 0.23);
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching());
    assert_eq!(rt.state.pad.iter().filter(|(_, p)| *p == TouchPhase::Ended).count(), 3);

    // Plain single-finger drag still works with zero regression.
    rt.touch(7, TouchPhase::Started, 160.0, 90.0, 0.30);
    rt.touch(7, TouchPhase::Moved, 210.0, 90.0, 0.31);
    rt.touch(7, TouchPhase::Ended, 210.0, 90.0, 0.32);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drags.contains(&Phase::Down) && rt.state.drags.contains(&Phase::Up));
}

#[test]
fn blur_cancel_pointer_tx_cancel_unmount_inert_modal_exiting_and_handler_drop_cancel_once() {
    struct C {
        show: bool,
        inert: bool,
        modal: bool,
        with_handler: bool,
        use_exit: bool,
        cancel_in_handler: bool,
        events: Vec<(u64, TouchPhase)>,
    }
    impl Default for C {
        fn default() -> Self {
            Self {
                show: true,
                inert: false,
                modal: false,
                with_handler: true,
                use_exit: false,
                cancel_in_handler: false,
                events: Vec::new(),
            }
        }
    }
    fn v(s: &C, _: &mut Cx<C>) -> El {
        let cancel_self = s.cancel_in_handler;
        let pad = s.show.then(|| {
            let mut e = el().key("pad").absolute(0.0, 0.0).size(200.0, 200.0);
            if s.with_handler {
                e = e.on_touch(move |s: &mut C, ev: TouchEvent, tx| {
                    s.events.push((ev.id, ev.phase));
                    if cancel_self && ev.phase == TouchPhase::Started {
                        tx.cancel_pointer();
                    }
                    true
                });
            }
            if s.inert { e.inert() } else { e }
        });
        let host = if s.use_exit {
            el().key("host").w_full().h_full().child_exit(Transition::offset(0.0, 20.0)).children(pad)
        } else {
            el().key("host").w_full().h_full().children(pad)
        };
        let sheet = s.modal.then(|| {
            el().key("sheet").absolute(50.0, 50.0).size(100.0, 100.0).modal(true, |s: &mut C| s.modal = false)
        });
        el().w_full().h_full().child(host).children(sheet)
    }

    // 1. Window blur cancels multiple active fingers in deterministic claim order; post-blur events ignored.
    let mut rt = Runtime::new(C::default(), v, (240.0, 240.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 20.0, 20.0, 0.0);
    rt.touch(2, TouchPhase::Started, 60.0, 20.0, 0.01);
    rt.frame(1.0 / 60.0);
    rt.touch(1, TouchPhase::Moved, 30.0, 30.0, 0.02); // queued before blur: must be dropped
    rt.window_focus(false);
    assert!(!rt.touching());
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.events,
        vec![
            (1, TouchPhase::Started),
            (2, TouchPhase::Started),
            (1, TouchPhase::Cancelled),
            (2, TouchPhase::Cancelled),
        ]
    );
    rt.touch(1, TouchPhase::Moved, 40.0, 40.0, 0.05);
    rt.touch(1, TouchPhase::Ended, 40.0, 40.0, 0.06);
    rt.touch(2, TouchPhase::Ended, 60.0, 20.0, 0.07);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.len(), 4, "orphan events after blur are ignored");

    // 2. cancel_pointer() before frame() drops un-dispatched Started with zero stray events.
    let mut rt_pend = Runtime::new(C::default(), v, (240.0, 240.0), Env::new(true, 1.0));
    rt_pend.frame(0.0);
    rt_pend.touch(1, TouchPhase::Started, 20.0, 20.0, 0.0);
    rt_pend.touch(1, TouchPhase::Moved, 30.0, 20.0, 0.01);
    rt_pend.cancel_pointer();
    assert!(!rt_pend.touching());
    rt_pend.frame(1.0 / 60.0);
    assert!(rt_pend.state.events.is_empty());

    // 3. tx.cancel_pointer() inside Started delivers Cancelled immediately and drops queued Moved/Ended.
    let mut rt_self = Runtime::new(C { cancel_in_handler: true, ..C::default() }, v, (240.0, 240.0), Env::new(true, 1.0));
    rt_self.frame(0.0);
    rt_self.touch(9, TouchPhase::Started, 20.0, 20.0, 0.0);
    rt_self.touch(9, TouchPhase::Moved, 40.0, 20.0, 0.01);
    rt_self.touch(9, TouchPhase::Ended, 40.0, 20.0, 0.02);
    rt_self.frame(1.0 / 60.0);
    assert_eq!(rt_self.state.events, vec![(9, TouchPhase::Started), (9, TouchPhase::Cancelled)]);

    // 4. Unmount, inert, modal occlusion, exiting subtree, and dropping on_touch each cancel once.
    for (label, use_exit, mutate) in [
        ("unmount", false, Box::new(|s: &mut C| s.show = false) as Box<dyn Fn(&mut C)>),
        ("inert", false, Box::new(|s: &mut C| s.inert = true)),
        ("modal", false, Box::new(|s: &mut C| s.modal = true)),
        ("exiting", true, Box::new(|s: &mut C| s.show = false)),
        ("handler_drop", false, Box::new(|s: &mut C| s.with_handler = false)),
    ] {
        let mut r = Runtime::new(C { use_exit, ..C::default() }, v, (240.0, 240.0), Env::new(true, 1.0));
        r.frame(0.0);
        r.touch(1, TouchPhase::Started, 20.0, 20.0, 0.0);
        r.frame(1.0 / 60.0);
        r.update(|s, _| mutate(s));
        r.frame(1.0 / 60.0);
        assert!(!r.touching(), "{label}: touching cleared after commit");
        assert!(r.has_pending_input(), "{label}: Cancelled queued for next frame");
        r.frame(1.0 / 60.0);
        assert_eq!(r.state.events, vec![(1, TouchPhase::Started), (1, TouchPhase::Cancelled)], "{label}");
        // New Started while blocked/gone is rejected.
        r.touch(2, TouchPhase::Started, 20.0, 20.0, 0.1);
        r.frame(1.0 / 60.0);
        assert_eq!(r.state.events.len(), 2, "{label}: no new Started delivered");
    }
}

#[test]
fn scale_and_rotate_transforms_map_to_local_and_preserve_window_and_size() {
    #[derive(Default)]
    struct S {
        scaled: Vec<TouchEvent>,
        rotated: Vec<TouchEvent>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().w_full()
            .h_full()
            .child(
                el().key("scaled")
                    .absolute(50.0, 50.0)
                    .size(100.0, 80.0)
                    .scale(2.0)
                    .on_touch(|s: &mut S, ev: TouchEvent, _| {
                        s.scaled.push(ev);
                        true
                    }),
            )
            .child(
                el().key("rotated")
                    .absolute(300.0, 100.0)
                    .size(100.0, 100.0)
                    .rotate(std::f32::consts::FRAC_PI_2)
                    .on_touch(|s: &mut S, ev: TouchEvent, _| {
                        s.rotated.push(ev);
                        true
                    }),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (500.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Center of scaled 100x80 at (50, 50) is (100, 90); +20 window pt right = +10 local pt.
    rt.touch(1, TouchPhase::Started, 100.0, 90.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 120.0, 110.0, 0.01);
    rt.touch(1, TouchPhase::Ended, 120.0, 110.0, 0.02);

    // Rotated 100x100 at (300, 100) has center (350, 150); +30 window pt right maps along local Y.
    let rot_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("rotated")).unwrap();
    let expected_rot = rt.core().to_local(rot_idx, 380.0, 150.0);
    rt.touch(2, TouchPhase::Started, 380.0, 150.0, 0.03);
    rt.touch(2, TouchPhase::Ended, 380.0, 150.0, 0.04);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.scaled.len(), 3);
    assert!(approx(rt.state.scaled[0].x, 50.0) && approx(rt.state.scaled[0].y, 40.0));
    assert!(approx(rt.state.scaled[1].x, 60.0) && approx(rt.state.scaled[1].y, 50.0));
    assert!(approx(rt.state.scaled[1].start_x, 50.0) && approx(rt.state.scaled[1].start_y, 40.0));
    assert!(approx(rt.state.scaled[1].w, 100.0) && approx(rt.state.scaled[1].h, 80.0));
    assert!(approx(rt.state.scaled[1].window_x, 120.0) && approx(rt.state.scaled[1].window_y, 110.0));

    assert_eq!(rt.state.rotated.len(), 2);
    assert!(approx(rt.state.rotated[0].x, expected_rot[0]) && approx(rt.state.rotated[0].y, expected_rot[1]));
    assert!(approx(rt.state.rotated[0].x, 50.0) && (rt.state.rotated[0].y - 50.0).abs() > 29.0);
}

#[test]
fn live_only_id_reuse_duplicate_start_non_finite_time_and_off_plane_cancel() {
    struct S {
        live_x: Live<f32>,
        live_only: bool,
        return_false_after_start: bool,
        events: Vec<(u64, TouchPhase, f32, f64)>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let lo = s.live_only;
        let rfas = s.return_false_after_start;
        el().key("pad")
            .size(200.0, 200.0)
            .on_touch(move |s: &mut S, ev: TouchEvent, tx| {
                if lo {
                    s.live_x.set(ev.x);
                    tx.live_only();
                    return true;
                }
                s.events.push((ev.id, ev.phase, ev.window_x, ev.time));
                !rfas || ev.phase == TouchPhase::Started
            })
    }

    // 1. tx.live_only() skips view commits across Started / Moved / Ended.
    let mut rt_live = Runtime::new(
        S { live_x: Live::new(0.0), live_only: true, return_false_after_start: false, events: Vec::new() },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_live.frame(0.0);
    let commits = rt_live.stats.commits;
    rt_live.touch(1, TouchPhase::Started, 25.0, 50.0, 0.0);
    rt_live.frame(1.0 / 60.0);
    rt_live.touch(1, TouchPhase::Moved, 125.0, 50.0, 0.02);
    rt_live.frame(1.0 / 60.0);
    rt_live.touch(1, TouchPhase::Ended, 150.0, 50.0, 0.04);
    rt_live.frame(1.0 / 60.0);
    assert_eq!(rt_live.stats.commits, commits, "live_only on_touch must skip view commits");
    assert!(approx(rt_live.state.live_x.get(), 150.0));

    // 2. Returning false on Moved/Ended preserves capture; same-frame id reuse & duplicate Started stay balanced.
    let mut rt = Runtime::new(
        S { live_x: Live::new(0.0), live_only: false, return_false_after_start: true, events: Vec::new() },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 10.0, 10.0, 0.1);
    rt.touch(1, TouchPhase::Moved, 40.0, 10.0, 0.2);
    rt.touch(1, TouchPhase::Ended, 50.0, 10.0, 0.3);
    rt.touch(1, TouchPhase::Started, 80.0, 10.0, f64::NAN);
    rt.touch(1, TouchPhase::Started, 90.0, 10.0, 0.5); // duplicate Started cancels prior 80.0 contact
    rt.frame(1.0 / 60.0);
    let seq: Vec<_> = rt.state.events.iter().map(|e| (e.0, e.1)).collect();
    assert_eq!(
        seq,
        vec![
            (1, TouchPhase::Started),
            (1, TouchPhase::Moved),
            (1, TouchPhase::Ended),
            (1, TouchPhase::Started),
            (1, TouchPhase::Cancelled),
            (1, TouchPhase::Started),
        ]
    );
    assert!(rt.state.events[3].3.is_finite(), "non-finite time falls back to steady clock");

    // 3. Off-plane mapped release cancels claimed finger at its own last mapped window point.
    rt.state.events.clear();
    rt.touch(1, TouchPhase::Moved, 111.0, 22.0, 0.6);
    rt.frame(1.0 / 60.0);
    let dispatched = rt.with_scoped_driver(|core, app| {
        core.dispatch_mapped_touch(app, 1, TouchPhase::Ended, None, 0.7, cx::PrimaryPointer::Touch)
    });
    assert!(dispatched);
    rt.frame(1.0 / 60.0);
    let last = rt.state.events.last().unwrap();
    assert_eq!(last.1, TouchPhase::Cancelled);
    assert!(approx(last.2, 111.0));
}

#[test]
fn touch_handler_erased_api_on_touch_any_and_chaining() {
    #[derive(Default)]
    struct S {
        log: Vec<&'static str>,
    }

    let h_new = TouchHandler::new(|s: &mut S, ev: TouchEvent, _| {
        s.log.push("new");
        ev.id == 1
    });
    let h_clone = h_new.clone();
    assert!(h_new.ptr_eq(&h_clone));
    assert!(format!("{h_new:?}").contains("TouchHandler"));

    let any_hits = Rc::new(Cell::new(0usize));
    let any_ref = any_hits.clone();
    let h_any = TouchHandler::any(move |_, tx| {
        any_ref.set(any_ref.get() + 1);
        tx.live_only();
        false
    });
    assert!(!h_new.ptr_eq(&h_any));

    let h_erased = TouchHandler::from_erased(|state: StateAccess<'_>, _, _| {
        state.downcast::<S>().log.push("erased");
        true
    });

    // Direct call + chaining short-circuit & speculative flag retraction.
    let mut s = S::default();
    let mut tx = Tx::default();
    assert!(h_new.call(StateAccess::new(States::one(&mut s)), TouchEvent::new(1, TouchPhase::Started), &mut tx));
    assert_eq!(s.log, vec!["new"]);

    let chained = el()
        .on_touch_handler(h_any)
        .chain_on_touch_handler(h_erased);
    let f = chained.handlers.gestures.as_deref().unwrap().touch.as_ref().unwrap();
    let mut tx2 = Tx::default();
    assert!(f(States::one(&mut s), TouchEvent::new(2, TouchPhase::Started), &mut tx2));
    assert_eq!(any_hits.get(), 1);
    assert_eq!(s.log, vec!["new", "erased"]);
    assert!(!tx2.live_only, "declined first handler's live_only must be cleared");

    // Runtime dispatch through on_touch_any.
    let seen = Rc::new(RefCell::new(Vec::new()));
    fn any_view(s: &Rc<RefCell<Vec<(u64, TouchPhase)>>>, _: &mut Cx<Rc<RefCell<Vec<(u64, TouchPhase)>>>>) -> El {
        let sc = s.clone();
        el().size(120.0, 120.0).on_touch_any(move |ev: TouchEvent, _| {
            sc.borrow_mut().push((ev.id, ev.phase));
            true
        })
    }
    let mut rt = Runtime::new(seen.clone(), any_view, (120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.touch(7, TouchPhase::Started, 30.0, 30.0, 0.0);
    rt.touch(7, TouchPhase::Ended, 30.0, 30.0, 0.05);
    rt.frame(1.0 / 60.0);
    assert_eq!(*seen.borrow(), vec![(7, TouchPhase::Started), (7, TouchPhase::Ended)]);
}

#[test]
fn on_touch_preserves_pointer_telemetry_across_phases_stylus_and_cancel() {
    #[derive(Default)]
    struct S { events: Vec<TouchEvent> }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("canvas").size(200.0, 200.0).on_touch(|s: &mut S, ev: TouchEvent, _| { s.events.push(ev); true })
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Direct finger touch telemetry across Started, Moved, Ended.
    let m_start = PointerMetrics::new().with_pressure(0.25).with_contact_size(12.0, 10.0);
    let m_move = PointerMetrics::new().with_pressure(0.75).with_contact_size(18.0, 14.0);
    let m_end = PointerMetrics::new().with_pressure(0.05).with_contact_size(9.0, 8.0);
    rt.touch_with_metrics(7, TouchPhase::Started, 40.0, 50.0, 0.1, Some(m_start));
    rt.touch_with_metrics(7, TouchPhase::Moved, 70.0, 60.0, 0.12, Some(m_move));
    rt.touch_with_metrics(7, TouchPhase::Ended, 75.0, 65.0, 0.15, Some(m_end));
    rt.frame(1.0 / 60.0);

    let got: Vec<_> = rt.state.events.iter().map(|e| (e.id, e.phase, e.pointer_kind(), e.pointer_id(), e.metrics())).collect();
    assert_eq!(got, vec![
        (7, TouchPhase::Started, PointerKind::Touch, 7, Some(m_start)),
        (7, TouchPhase::Moved, PointerKind::Touch, 7, Some(m_move)),
        (7, TouchPhase::Ended, PointerKind::Touch, 7, Some(m_end)),
    ]);

    // 2. Host-reported TouchPhase::Cancelled carries its cancellation telemetry.
    rt.state.events.clear();
    let m_cancel = PointerMetrics::new().with_pressure(0.4).with_contact_size(11.0, 11.0);
    rt.touch_with_metrics(8, TouchPhase::Started, 30.0, 30.0, 0.2, Some(m_start));
    rt.touch_with_metrics(8, TouchPhase::Cancelled, 35.0, 35.0, 0.22, Some(m_cancel));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.len(), 2);
    let c = rt.state.events[1];
    assert_eq!((c.phase, c.pointer_kind(), c.pointer_id(), c.metrics()), (TouchPhase::Cancelled, PointerKind::Touch, 8, Some(m_cancel)));

    // 3. Stylus/pen telemetry survives direct delivery and synthetic cancel_pointer keeps last telemetry.
    rt.state.events.clear();
    let m_pen_start = PointerMetrics::new()
        .with_pressure(0.5).with_tilt(20.0, -15.0).with_twist(90.0)
        .with_contact_size(3.0, 2.5).with_tangential_pressure(0.3).with_barrel(true);
    let m_pen_move = PointerMetrics::new()
        .with_pressure(0.9).with_tilt(35.0, 10.0).with_twist(135.0)
        .with_contact_size(4.0, 3.0).with_eraser(true);
    rt.with_scoped_driver(|core, app| {
        core.with_pointer_telemetry(PointerTelemetry::pen(19, Some(m_pen_start)), |rt| {
            rt.touch_with_pointer(app, 19, TouchPhase::Started, 60.0, 60.0, 0.3, cx::PrimaryPointer::Hover);
        });
        core.with_pointer_telemetry(PointerTelemetry::pen(19, Some(m_pen_move)), |rt| {
            rt.touch_with_pointer(app, 19, TouchPhase::Moved, 80.0, 70.0, 0.32, cx::PrimaryPointer::Hover);
        });
    });
    rt.frame(1.0 / 60.0);
    rt.cancel_pointer();
    rt.frame(1.0 / 60.0);
    let pen_got: Vec<_> = rt.state.events.iter().map(|e| (e.phase, e.pointer_kind(), e.pointer_id(), e.metrics())).collect();
    assert_eq!(pen_got, vec![
        (TouchPhase::Started, PointerKind::Pen, 19, Some(m_pen_start)),
        (TouchPhase::Moved, PointerKind::Pen, 19, Some(m_pen_move)),
        (TouchPhase::Cancelled, PointerKind::Pen, 19, Some(m_pen_move)),
    ]);

    // 4. Plain rt.touch(...) without scoped telemetry defaults to Touch + id + None metrics.
    rt.state.events.clear();
    rt.touch(99, TouchPhase::Started, 20.0, 20.0, 0.4);
    rt.touch(99, TouchPhase::Ended, 20.0, 20.0, 0.42);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.len(), 2);
    for ev in &rt.state.events {
        assert_eq!((ev.pointer_kind(), ev.pointer_id(), ev.metrics()), (PointerKind::Touch, 99, None));
    }
}

#[test]
fn declined_on_touch_preserves_pointer_telemetry_for_press_drag_and_long_press_drag() {
    #[derive(Default)]
    struct S {
        touch_seen: Vec<TouchEvent>,
        presses: Vec<PointerEvent>,
        drags: Vec<(Phase, PointerKind, u64, Option<PointerMetrics>, bool)>,
        lp_drags: Vec<(Phase, PointerKind, u64, Option<PointerMetrics>, bool)>,
        raw_claimed: Vec<TouchEvent>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(400.0, 200.0)
            .child(
                el().key("press_btn").absolute(0.0, 0.0).size(100.0, 100.0)
                    .on_touch(|s: &mut S, ev: TouchEvent, _| { s.touch_seen.push(ev); false })
                    .on_press(|s: &mut S, tx: &mut Tx| { if let Some(p) = tx.press_point() { s.presses.push(p); } }),
            )
            .child(
                el().key("drag_pad").absolute(100.0, 0.0).size(100.0, 100.0)
                    .touch_drags_at_once()
                    .on_touch(|s: &mut S, ev: TouchEvent, _| { s.touch_seen.push(ev); false })
                    .on_drag(|s: &mut S, d: &mut Drag, _| {
                        s.drags.push((d.phase, d.pointer_kind(), d.pointer_id(), d.metrics(), d.touch()));
                    }),
            )
            .child(
                el().key("lp_pad").absolute(200.0, 0.0).size(100.0, 100.0)
                    .long_press_delay(Duration::from_millis(200))
                    .on_touch(|s: &mut S, ev: TouchEvent, _| { s.touch_seen.push(ev); false })
                    .on_long_press_drag(|s: &mut S, d: &mut Drag, _| {
                        s.lp_drags.push((d.phase, d.pointer_kind(), d.pointer_id(), d.metrics(), d.touch()));
                    }),
            )
            .child(
                el().key("raw_pad").absolute(300.0, 0.0).size(100.0, 100.0)
                    .on_touch(|s: &mut S, ev: TouchEvent, _| { s.raw_claimed.push(ev); true }),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Declined on_touch -> on_press preserves press_point telemetry.
    let m_press_down = PointerMetrics::new().with_pressure(0.45).with_contact_size(12.0, 11.0);
    let m_press_up = PointerMetrics::new().with_pressure(0.35).with_contact_size(10.0, 9.0);
    rt.touch_with_metrics(11, TouchPhase::Started, 50.0, 50.0, 0.0, Some(m_press_down));
    rt.touch_with_metrics(11, TouchPhase::Ended, 50.0, 50.0, 0.04, Some(m_press_up));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.touch_seen.len(), 1);
    assert_eq!(rt.state.touch_seen[0].metrics(), Some(m_press_down));
    assert_eq!(rt.state.presses.len(), 1);
    let p = rt.state.presses[0];
    assert_eq!((p.pointer_kind(), p.pointer_id(), p.metrics(), p.touch()), (PointerKind::Touch, 11, Some(m_press_up), true));

    // 2. Declined on_touch -> same-frame on_drag preserves per-sample telemetry on Down/Move/Up.
    let m_d0 = PointerMetrics::new().with_pressure(0.2).with_contact_size(10.0, 10.0);
    let m_d1 = PointerMetrics::new().with_pressure(0.8).with_contact_size(16.0, 14.0);
    let m_d2 = PointerMetrics::new().with_pressure(0.1).with_contact_size(8.0, 8.0);
    rt.touch_with_metrics(12, TouchPhase::Started, 120.0, 50.0, 0.1, Some(m_d0));
    rt.touch_with_metrics(12, TouchPhase::Moved, 160.0, 50.0, 0.12, Some(m_d1));
    rt.touch_with_metrics(12, TouchPhase::Ended, 175.0, 50.0, 0.14, Some(m_d2));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drags, vec![(Phase::Down, PointerKind::Touch, 12, Some(m_d0), true), (Phase::Move, PointerKind::Touch, 12, Some(m_d1), true), (Phase::Move, PointerKind::Touch, 12, Some(m_d2), true), (Phase::Up, PointerKind::Touch, 12, Some(m_d2), true)]);

    // 3. Declined on_touch -> on_long_press_drag preserves telemetry on Down (hold fire), Move, Up.
    let m_lp0 = PointerMetrics::new().with_pressure(0.55).with_contact_size(13.0, 12.0);
    let m_lp1 = PointerMetrics::new().with_pressure(0.85).with_contact_size(17.0, 15.0);
    let m_lp2 = PointerMetrics::new().with_pressure(0.15).with_contact_size(9.0, 9.0);
    let m_raw = PointerMetrics::new().with_pressure(0.6).with_contact_size(14.0, 14.0);
    rt.touch_with_metrics(13, TouchPhase::Started, 250.0, 50.0, 0.2, Some(m_lp0));
    rt.frame(0.0);
    rt.frame(0.25);
    // Start a pending on_touch on raw_pad so finger 13's Move/End also replay through RawTouchAction.
    rt.touch_with_metrics(14, TouchPhase::Started, 350.0, 50.0, 0.5, Some(m_raw));
    rt.touch_with_metrics(13, TouchPhase::Moved, 280.0, 60.0, 0.52, Some(m_lp1));
    rt.touch_with_metrics(13, TouchPhase::Ended, 290.0, 65.0, 0.55, Some(m_lp2));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.lp_drags, vec![(Phase::Down, PointerKind::Touch, 13, Some(m_lp0), true), (Phase::Move, PointerKind::Touch, 13, Some(m_lp1), true), (Phase::Move, PointerKind::Touch, 13, Some(m_lp2), true), (Phase::Up, PointerKind::Touch, 13, Some(m_lp2), true)]);
    assert_eq!(rt.state.raw_claimed.len(), 1);
    assert_eq!((rt.state.raw_claimed[0].id, rt.state.raw_claimed[0].metrics()), (14, Some(m_raw)));
}

#[test]
fn fifo_queued_token_zero_touch_preserves_pointer_telemetry() {
    #[derive(Default)]
    struct S {
        presses: Vec<PointerEvent>,
        drags: Vec<(Phase, PointerKind, u64, Option<PointerMetrics>, bool)>,
        raw: Vec<TouchEvent>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(200.0, 200.0)
            .child(
                el().key("dragger").absolute(0.0, 0.0).size(100.0, 100.0).touch_drags_at_once()
                    .on_drag(|s: &mut S, d: &mut Drag, _| {
                        s.drags.push((d.phase, d.pointer_kind(), d.pointer_id(), d.metrics(), d.touch()));
                    }),
            )
            .child(
                el().key("btn").absolute(0.0, 100.0).size(100.0, 100.0)
                    .on_press(|s: &mut S, tx: &mut Tx| { if let Some(p) = tx.press_point() { s.presses.push(p); } }),
            )
            .child(
                el().key("raw").absolute(100.0, 0.0).size(100.0, 200.0)
                    .on_touch(|s: &mut S, ev: TouchEvent, _| { s.raw.push(ev); true }),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Finger 21 enters TouchState directly; finger 22 queues a pending `on_touch`, forcing
    // finger 21's Moved & Ended through token == 0 FIFO replay.
    let m0 = PointerMetrics::new().with_pressure(0.3).with_contact_size(11.0, 10.0);
    let m1 = PointerMetrics::new().with_pressure(0.75).with_contact_size(15.0, 14.0);
    let m2 = PointerMetrics::new().with_pressure(0.2).with_contact_size(9.0, 8.0);
    let m_raw = PointerMetrics::new().with_pressure(0.65).with_contact_size(13.0, 13.0);
    rt.touch_with_metrics(21, TouchPhase::Started, 30.0, 40.0, 0.0, Some(m0));
    rt.touch_with_metrics(22, TouchPhase::Started, 150.0, 40.0, 0.01, Some(m_raw));
    rt.touch_with_metrics(21, TouchPhase::Moved, 70.0, 40.0, 0.02, Some(m1));
    rt.touch_with_metrics(21, TouchPhase::Ended, 80.0, 40.0, 0.03, Some(m2));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drags, vec![(Phase::Down, PointerKind::Touch, 21, Some(m0), true), (Phase::Move, PointerKind::Touch, 21, Some(m1), true), (Phase::Move, PointerKind::Touch, 21, Some(m2), true), (Phase::Up, PointerKind::Touch, 21, Some(m2), true)]);
    assert_eq!(rt.state.raw.len(), 1);
    assert_eq!((rt.state.raw[0].id, rt.state.raw[0].metrics()), (22, Some(m_raw)));

    rt.touch_with_metrics(22, TouchPhase::Ended, 150.0, 40.0, 0.05, Some(m_raw));
    rt.frame(1.0 / 60.0);

    // 2. Finger 31 enters TouchState directly on `btn`; finger 32 queues a pending `on_touch`,
    // forcing finger 31's Ended through token == 0 FIFO replay into `on_press`.
    let m_tap_down = PointerMetrics::new().with_pressure(0.4).with_contact_size(10.0, 10.0);
    let m_tap_up = PointerMetrics::new().with_pressure(0.5).with_contact_size(12.0, 11.0);
    rt.touch_with_metrics(31, TouchPhase::Started, 40.0, 140.0, 0.1, Some(m_tap_down));
    rt.touch_with_metrics(32, TouchPhase::Started, 150.0, 140.0, 0.11, Some(m_raw));
    rt.touch_with_metrics(31, TouchPhase::Ended, 40.0, 140.0, 0.12, Some(m_tap_up));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.presses.len(), 1);
    let press = rt.state.presses[0];
    assert_eq!((press.pointer_kind(), press.pointer_id(), press.metrics(), press.touch()), (PointerKind::Touch, 31, Some(m_tap_up), true));
}
