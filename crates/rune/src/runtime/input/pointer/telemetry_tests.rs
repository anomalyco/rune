use std::cell::Cell;
use std::mem::size_of;
use std::rc::Rc;

use crate::el::PointerTelemetry;
use crate::{
    Cx, Drag, El, Env, Key, KeyEvent, Phase, PointerEvent, PointerKind, PointerMetrics, Runtime,
    ScrollSpec, TouchPhase, Tx, col, el,
};

#[test]
fn mouse_events_report_default_kind_id_and_none_metrics() {
    #[derive(Default)]
    struct S {
        moves: Vec<PointerEvent>,
        press: Option<PointerEvent>,
        drags: Vec<(Phase, PointerKind, u64, Option<PointerMetrics>, bool)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("pad")
            .size(120.0, 80.0)
            .on_pointer_move_local(|s: &mut S, ev, _| s.moves.push(ev))
            .on_press(|s: &mut S, tx: &mut Tx| s.press = tx.press_point())
            .on_drag(|s: &mut S, d: &mut Drag, _| {
                s.drags.push((d.phase, d.pointer_kind(), d.pointer_id(), d.metrics(), d.touch()));
            })
    }
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(0.0);

    let mv = rt.state.moves.first().copied().expect("mouse move");
    assert_eq!(mv.pointer_kind(), PointerKind::Mouse);
    assert_eq!(mv.pointer_id(), 0);
    assert_eq!(mv.metrics(), None);
    assert!(!mv.touch());

    let p = rt.state.press.expect("press_point");
    assert_eq!(p.pointer_kind(), PointerKind::Mouse);
    assert_eq!(p.pointer_id(), 0);
    assert_eq!(p.metrics(), None);
    assert!(!p.touch());

    assert_eq!(rt.state.drags.len(), 2);
    for (_, kind, id, metrics, touch) in &rt.state.drags {
        assert_eq!(*kind, PointerKind::Mouse);
        assert_eq!(*id, 0);
        assert_eq!(*metrics, None);
        assert!(!*touch);
    }
}

#[test]
fn pen_hover_and_drag_deliver_live_telemetry_with_touch_false() {
    #[derive(Default)]
    struct S {
        hovered: bool,
        moves: Vec<PointerEvent>,
        any_press: Vec<PointerEvent>,
        drags: Vec<(Phase, PointerKind, u64, Option<PointerMetrics>, bool)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("canvas")
            .size(200.0, 200.0)
            .on_hover_change(|s: &mut S, h, _| s.hovered = h)
            .on_pointer_move_local(|s: &mut S, ev, _| s.moves.push(ev))
            .on_any_press(|s: &mut S, _, ev, _| s.any_press.push(ev))
            .on_drag(|s: &mut S, d: &mut Drag, _| {
                s.drags.push((d.phase, d.pointer_kind(), d.pointer_id(), d.metrics(), d.touch()));
            })
    }
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let m_hover = PointerMetrics::new().with_pressure(0.0).with_tilt(12.0, -8.0).with_twist(30.0);
    let m_down = PointerMetrics::new()
        .with_pressure(0.25)
        .with_tilt(20.0, -10.0)
        .with_twist(45.0)
        .with_contact_size(2.0, 2.0)
        .with_barrel(true);
    let m_mid = PointerMetrics::new()
        .with_pressure(0.85)
        .with_tilt(32.0, 14.0)
        .with_twist(90.0)
        .with_contact_size(3.5, 2.5)
        .with_tangential_pressure(0.4)
        .with_eraser(true);
    let m_up = PointerMetrics::new().with_pressure(0.0).with_tilt(32.0, 14.0).with_twist(90.0);

    rt.pointer_move_with(40.0, 40.0, PointerKind::Pen, 77, Some(m_hover));
    rt.frame(0.0);
    assert!(rt.state.hovered, "pen hover activates El::on_hover");
    assert_eq!(rt.state.moves.len(), 1);
    assert_eq!(rt.state.moves[0].pointer_kind(), PointerKind::Pen);
    assert_eq!(rt.state.moves[0].pointer_id(), 77);
    assert_eq!(rt.state.moves[0].metrics(), Some(m_hover));
    assert!(!rt.state.moves[0].touch());

    rt.pointer_down_with(40.0, 40.0, PointerKind::Pen, 77, Some(m_down));
    rt.pointer_move_with(80.0, 60.0, PointerKind::Pen, 77, Some(m_mid));
    rt.pointer_up_with(80.0, 60.0, PointerKind::Pen, 77, Some(m_up));
    rt.frame(0.0);

    assert_eq!(rt.state.any_press.len(), 1);
    assert_eq!(rt.state.any_press[0].pointer_kind(), PointerKind::Pen);
    assert_eq!(rt.state.any_press[0].pointer_id(), 77);
    assert_eq!(rt.state.any_press[0].metrics(), Some(m_down));
    assert!(!rt.state.any_press[0].touch());

    assert_eq!(rt.state.drags.len(), 3);
    assert_eq!(rt.state.drags[0], (Phase::Down, PointerKind::Pen, 77, Some(m_down), false));
    assert_eq!(rt.state.drags[1], (Phase::Move, PointerKind::Pen, 77, Some(m_mid), false));
    assert_eq!(rt.state.drags[2], (Phase::Up, PointerKind::Pen, 77, Some(m_up), false));
}

#[test]
fn stationary_pen_pressure_ramp_is_not_coalesced_away() {
    #[derive(Default)]
    struct S {
        pressures: Vec<Option<f32>>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("pad")
            .size(100.0, 100.0)
            .on_drag(|s: &mut S, d: &mut Drag, _| {
                s.pressures.push(d.metrics().and_then(|m| m.pressure));
            })
    }
    let mut rt = Runtime::new(S::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let m0 = PointerMetrics::new().with_pressure(0.2);
    let m1 = PointerMetrics::new().with_pressure(0.75);
    rt.pointer_down_with(50.0, 50.0, PointerKind::Pen, 5, Some(m0));
    let changed = rt.with_scoped_driver(|core, app| {
        core.with_pointer_telemetry(PointerTelemetry::pen(5, Some(m1)), |rt| {
            rt.observe_pointer(app, 50.0, 50.0)
        })
    });
    assert!(changed, "pressure ramp at identical (x, y) must wake observe_pointer");
    // Identical position AND identical metrics stays quiet.
    let dup = rt.with_scoped_driver(|core, app| {
        core.with_pointer_telemetry(PointerTelemetry::pen(5, Some(m1)), |rt| {
            rt.observe_pointer(app, 50.0, 50.0)
        })
    });
    assert!(!dup, "duplicate position and identical metrics stays quiet");
    rt.frame(0.0);
    assert_eq!(rt.state.pressures, vec![Some(0.2), Some(0.75)]);
}

#[test]
fn pen_drag_in_scroll_view_does_not_pan_while_finger_touch_pans() {
    let saw_touch_controls = Rc::new(Cell::new(false));
    let mut rt = Runtime::new(
        saw_touch_controls.clone(),
        |flag: &Rc<Cell<bool>>, cx: &mut Cx<Rc<Cell<bool>>>| {
            flag.set(cx.touch_controls());
            col().key("list")
                .size(200.0, 200.0)
                .scroll(ScrollSpec::default())
                .child(el().size(200.0, 1200.0))
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let list_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("list")).unwrap().id;

    // Stylus drag via unified platform dispatcher does NOT pan scroll view or enable touch_controls.
    let pen_m = PointerMetrics::new().with_pressure(0.6).with_tilt(10.0, 5.0);
    let pen_tel = PointerTelemetry::pen(11, Some(pen_m));
    rt.dispatch_platform_pointer(11, TouchPhase::Started, 100.0, 160.0, 0.0, pen_tel);
    rt.dispatch_platform_pointer(11, TouchPhase::Moved, 100.0, 40.0, 0.02, pen_tel);
    rt.dispatch_platform_pointer(11, TouchPhase::Ended, 100.0, 40.0, 0.04, pen_tel);
    rt.frame(0.0);
    assert_eq!(rt.scroll.scrolls[&list_id].offset, 0.0, "pen drag must not scroll-pan");
    assert!(!saw_touch_controls.get(), "pen must keep Cx::touch_controls false");

    // Finger touch drag DOES scroll-pan and enables touch_controls.
    let finger_m = PointerMetrics::new().with_pressure(0.5).with_contact_size(14.0, 14.0);
    let finger_tel = PointerTelemetry::touch(22, Some(finger_m));
    rt.dispatch_platform_pointer(22, TouchPhase::Started, 100.0, 160.0, 0.1, finger_tel);
    for step in 1..=4 {
        rt.dispatch_platform_pointer(
            22,
            TouchPhase::Moved,
            100.0,
            160.0 - 25.0 * step as f32,
            0.1 + 0.01 * step as f64,
            finger_tel,
        );
    }
    rt.dispatch_platform_pointer(22, TouchPhase::Ended, 100.0, 60.0, 0.15, finger_tel);
    rt.frame(1.0 / 60.0);
    assert!(rt.scroll.scrolls[&list_id].offset > 40.0, "finger touch still scroll-pans");
    assert!(saw_touch_controls.get(), "finger touch activates Cx::touch_controls");
}

#[test]
fn pen_tap_cancel_touch_metrics_and_keyboard_reset() {
    #[derive(Default)]
    struct S {
        press: Vec<(bool, PointerEvent)>,
        drags: Vec<(Phase, bool, PointerKind, u64, Option<PointerMetrics>, bool)>,
        secondary: Vec<PointerEvent>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 200.0)
            .child(
                el().key("btn")
                    .size(100.0, 60.0)
                    .focusable(true)
                    .on_press(|s: &mut S, tx: &mut Tx| {
                        if let Some(p) = tx.press_point() {
                            s.press.push((tx.touch_tap(), p));
                        }
                    })
                    .on_secondary_press_local(|s: &mut S, ev, _| s.secondary.push(ev)),
            )
            .child(
                el().key("dragger")
                    .size(100.0, 60.0)
                    .touch_drags_at_once()
                    .on_drag(|s: &mut S, d: &mut Drag, _| {
                        s.drags.push((d.phase, d.cancelled(), d.pointer_kind(), d.pointer_id(), d.metrics(), d.touch()));
                    }),
            )
    }
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Pen tap -> touch_tap() == false, press_point carries Pen + id + metrics.
    let m_pen = PointerMetrics::new().with_pressure(0.55).with_tilt(-15.0, 25.0);
    rt.pointer_down_with(30.0, 20.0, PointerKind::Pen, 3, Some(m_pen));
    rt.pointer_up_with(30.0, 20.0, PointerKind::Pen, 3, Some(m_pen));
    rt.frame(0.0);
    assert_eq!(rt.state.press.len(), 1);
    assert!(!rt.state.press[0].0);
    assert_eq!(rt.state.press[0].1.pointer_kind(), PointerKind::Pen);
    assert_eq!(rt.state.press[0].1.pointer_id(), 3);
    assert_eq!(rt.state.press[0].1.metrics(), Some(m_pen));
    assert!(!rt.state.press[0].1.touch());

    // 2. Touch tap with metrics -> touch_tap() == true, press_point carries Touch + id + metrics.
    let m_touch = PointerMetrics::new().with_pressure(0.7).with_contact_size(12.0, 10.0);
    rt.touch_with_metrics(42, TouchPhase::Started, 30.0, 20.0, 1.0, Some(m_touch));
    rt.touch_with_metrics(42, TouchPhase::Ended, 30.0, 20.0, 1.02, Some(m_touch));
    rt.frame(0.0);
    assert_eq!(rt.state.press.len(), 2);
    assert!(rt.state.press[1].0);
    assert_eq!(rt.state.press[1].1.pointer_kind(), PointerKind::Touch);
    assert_eq!(rt.state.press[1].1.pointer_id(), 42);
    assert_eq!(rt.state.press[1].1.metrics(), Some(m_touch));
    assert!(rt.state.press[1].1.touch());

    // 3. Pen cancel via platform dispatcher preserves latest pen telemetry on cancelled Up.
    let tel_pen = PointerTelemetry::pen(9, Some(m_pen));
    rt.dispatch_platform_pointer(9, TouchPhase::Started, 30.0, 80.0, 2.0, tel_pen);
    rt.dispatch_platform_pointer(9, TouchPhase::Cancelled, 30.0, 80.0, 2.05, tel_pen);
    rt.frame(0.0);
    assert_eq!(rt.state.drags.last(), Some(&(Phase::Up, true, PointerKind::Pen, 9, Some(m_pen), false)));

    // 4. Plain rt.touch(88, ...) still reports PointerKind::Touch & pointer_id == 88.
    rt.touch(88, TouchPhase::Started, 30.0, 80.0, 3.0);
    rt.touch(88, TouchPhase::Ended, 30.0, 80.0, 3.02);
    rt.frame(0.0);
    let last_touch_drag = rt.state.drags.last().copied().expect("touch drag");
    assert_eq!(last_touch_drag.2, PointerKind::Touch);
    assert_eq!(last_touch_drag.3, 88);
    assert_eq!(last_touch_drag.4, None);
    assert!(last_touch_drag.5);

    // 5. Keyboard context menu always reports PointerKind::Mouse with None metrics.
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(0.0);
    let sec = rt.state.secondary.first().copied().expect("keyboard ContextMenu delivered");
    assert_eq!(sec.pointer_kind(), PointerKind::Mouse);
    assert_eq!(sec.pointer_id(), 0);
    assert_eq!(sec.metrics(), None);
    assert!(!sec.touch());

    assert_eq!(size_of::<El>(), 192);
    assert!(size_of::<Tx>() <= 400);
}

#[test]
fn winit_force_conversion_sanitizes_normalized_and_calibrated() {
    use crate::window::winit_force_to_pressure;
    use winit::event::Force;
    assert_eq!(winit_force_to_pressure(None), None);
    assert_eq!(winit_force_to_pressure(Some(Force::Normalized(0.5))), Some(0.5));
    assert_eq!(winit_force_to_pressure(Some(Force::Normalized(2.0))), Some(1.0));
    assert_eq!(winit_force_to_pressure(Some(Force::Normalized(-0.3))), Some(0.0));
    assert_eq!(winit_force_to_pressure(Some(Force::Normalized(f64::NAN))), None);
    assert_eq!(
        winit_force_to_pressure(Some(Force::Calibrated {
            force: 2.0,
            max_possible_force: 4.0,
            altitude_angle: None,
        })),
        Some(0.5)
    );
    assert_eq!(
        winit_force_to_pressure(Some(Force::Calibrated {
            force: 1.0,
            max_possible_force: 0.0,
            altitude_angle: None,
        })),
        None
    );
}