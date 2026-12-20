//! Tests and vendored-winit guards for Linux Wayland top-level `wl_pointer::axis_value120`
//! high-resolution mouse wheel support and v7 fallback (#5055).

use crate::input::host_events::{
    CompactOptF32, WheelInput, WheelOutcome, WheelSourceKind, line_delta_is_notch, line_delta_is_notch_for_source,
    to_wheel_scroll_delta, wheel_core,
};
use crate::platform::layer_shell_machine::pointer as ls_pointer;
use crate::runtime::wheel_delta;
use crate::{Cx, El, Env, GesturePhase, Mods, Runtime, ScrollSpec, col, el};
use winit::event::{MouseScrollDelta, MouseScrollSource};

fn value120_to_lines(value120: i32) -> f32 {
    if value120 == 0 {
        0.0
    } else if value120 % 120 == 0 {
        -(value120 / 120) as f32
    } else {
        -(f64::from(value120) / 120.0) as f32
    }
}

fn scroll_rt() -> Runtime<()> {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 300.0).child(
            col().key("list").size(300.0, 300.0).scroll(ScrollSpec::default()).children((0..40).map(|_| {
                el().size(300.0, 40.0)
            })),
        )
    }
    let mut rt = Runtime::new((), view, (300.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.pointer_move(150.0, 150.0);
    rt
}

fn scroll_y(rt: &Runtime<()>) -> f64 {
    let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("list")).unwrap().id;
    rt.core().semantic_view().scroll_state(id).unwrap().offset
}

#[test]
fn wayland_axis_value120_fractional_and_whole_detents_match_layer_shell() {
    let plain = Mods::default();
    let mut ls = ls_pointer::State::default();

    for (v120, expected_dy, expected_ticks, expected_notch) in [
        (15, -15.0_f32, -0.125_f32, true),
        (30, -30.0_f32, -0.25_f32, true),
        (60, -60.0_f32, -0.5_f32, true),
        (120, -120.0_f32, -1.0_f32, true),
        (-120, 120.0_f32, 1.0_f32, true),
    ] {
        // Layer-shell v8 `axis_value120` reference path.
        assert!(ls_pointer::step(&mut ls, ls_pointer::Event::AxisSource(ls_pointer::AxisSource::Wheel)).is_empty());
        assert!(
            ls_pointer::step(
                &mut ls,
                ls_pointer::Event::AxisValue120 { axis: ls_pointer::Axis::Vertical, value120: v120 },
            )
            .is_empty()
        );
        assert!(
            ls_pointer::step(
                &mut ls,
                ls_pointer::Event::Axis { axis: ls_pointer::Axis::Vertical, value: f64::from(v120) / 8.0 },
            )
            .is_empty()
        );
        let ls_pointer::Effect::Wheel(ls_wheel) = ls_pointer::step(
            &mut ls,
            ls_pointer::Event::Frame { mods: plain, framed: true },
        )
        .into_iter()
        .next()
        .expect("layer-shell wheel effect");

        // Top-level Wayland winit `LineDelta` produced from `value120_to_lines`.
        let delta = MouseScrollDelta::LineDelta(0.0, value120_to_lines(v120));
        let (dx, dy) = wheel_delta(to_wheel_scroll_delta(delta), 2.0, false, ls_pointer::WHEEL_LINE_POINTS);
        let notch = line_delta_is_notch_for_source(delta, MouseScrollSource::Wheel, false, true);

        assert_eq!((dx, dy), (0.0, expected_dy), "value120={v120} window-point delta");
        assert_eq!((dx, dy), (ls_wheel.dx, ls_wheel.dy), "value120={v120} must match layer-shell delta");
        assert_eq!(notch, expected_notch, "value120={v120} notch classification");
        assert_eq!(notch, ls_wheel.notch, "value120={v120} must match layer-shell notch");
        assert_eq!(ls_wheel.ticks, Some(expected_ticks), "value120={v120} ticks");
        assert_eq!(ls_wheel.ticks_x, Some(0.0), "value120={v120} vertical detent keeps ticks_x=0");
        assert!(!ls_wheel.precise);
        assert_eq!(ls_wheel.phase, GesturePhase::Moved);
    }

    // Defensive: a `Finger` source combined with `value120` stays un-eased.
    assert!(ls_pointer::step(&mut ls, ls_pointer::Event::AxisSource(ls_pointer::AxisSource::Finger)).is_empty());
    assert!(
        ls_pointer::step(
            &mut ls,
            ls_pointer::Event::AxisValue120 { axis: ls_pointer::Axis::Vertical, value120: 15 },
        )
        .is_empty()
    );
    let ls_pointer::Effect::Wheel(finger_wheel) = ls_pointer::step(
        &mut ls,
        ls_pointer::Event::Frame { mods: plain, framed: true },
    )
    .into_iter()
    .next()
    .expect("finger value120 effect");
    assert!(!finger_wheel.notch && finger_wheel.source == WheelSourceKind::Known);
    assert!(!line_delta_is_notch_for_source(
        MouseScrollDelta::LineDelta(0.0, value120_to_lines(15)),
        MouseScrollSource::Touchpad,
        false,
        true,
    ));

    // Sub-detent (`15`, `30`, `60`) from a mouse wheel glides on `WheelCurve` and preserves exact
    // proportional distance (`15 + 30 + 60 = 105 pt`).
    let mut rt = scroll_rt();
    for v120 in [15, 30, 60] {
        let lines = value120_to_lines(v120);
        let delta = MouseScrollDelta::LineDelta(0.0, lines);
        let (dx, dy) = wheel_delta(to_wheel_scroll_delta(delta), 2.0, false, ls_pointer::WHEEL_LINE_POINTS);
        let notch = line_delta_is_notch_for_source(delta, MouseScrollSource::Wheel, false, true);
        assert!(notch);
        assert_eq!(
            wheel_core(
                rt.core_mut(),
                WheelInput {
                    dx,
                    dy,
                    ticks: CompactOptF32::some(lines),
                    ticks_x: CompactOptF32::some(0.0),
                    unrouted_dy: None,
                    page: false,
                    mods: plain,
                    phase: GesturePhase::Moved,
                    cancelled: false,
                    precise: false,
                    notch,
                    pinch: true, source: WheelSourceKind::HiResWheel,
                },
            ),
            WheelOutcome::Scrolled,
        );
        assert!(rt.frame(1.0 / 60.0), "fractional wheel value120={v120} must glide on WheelCurve");
    }
    assert!(scroll_y(&rt) > 0.0 && scroll_y(&rt) < 105.0, "expected mid-ease offset, got {}", scroll_y(&rt));
    let mut settled = false;
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) {
            settled = true;
            break;
        }
    }
    assert!(settled, "fractional wheel ease must settle idle");
    assert!((scroll_y(&rt) - 105.0).abs() < 1e-3, "expected 105.0, got {}", scroll_y(&rt));

    // A whole detent (`120`) also glides on `WheelCurve`.
    let mut rt_notch = scroll_rt();
    let lines = value120_to_lines(120);
    let delta = MouseScrollDelta::LineDelta(0.0, lines);
    let (dx, dy) = wheel_delta(to_wheel_scroll_delta(delta), 2.0, false, ls_pointer::WHEEL_LINE_POINTS);
    let notch = line_delta_is_notch(delta, false, true);
    assert!(notch);
    assert_eq!(
        wheel_core(
            rt_notch.core_mut(),
            WheelInput {
                dx,
                dy,
                ticks: CompactOptF32::some(lines),
                ticks_x: CompactOptF32::some(0.0),
                unrouted_dy: None,
                page: false,
                mods: plain,
                phase: GesturePhase::Moved,
                cancelled: false,
                precise: false,
                notch,
                pinch: true, source: WheelSourceKind::HiResWheel,
            },
        ),
        WheelOutcome::Scrolled,
    );
    assert!(rt_notch.frame(1.0 / 60.0), "whole detent value120=120 must glide on WheelCurve");
}

#[test]
fn wayland_v7_discrete_fallback_matches_value120_detent() {
    let plain = Mods::default();
    let mut ls = ls_pointer::State::default();

    assert!(ls_pointer::step(&mut ls, ls_pointer::Event::AxisSource(ls_pointer::AxisSource::Wheel)).is_empty());
    assert!(
        ls_pointer::step(
            &mut ls,
            ls_pointer::Event::AxisDiscrete { axis: ls_pointer::Axis::Vertical, discrete: 1 },
        )
        .is_empty()
    );
    assert!(
        ls_pointer::step(
            &mut ls,
            ls_pointer::Event::Axis { axis: ls_pointer::Axis::Vertical, value: 15.0 },
        )
        .is_empty()
    );
    let ls_pointer::Effect::Wheel(v7_wheel) = ls_pointer::step(
        &mut ls,
        ls_pointer::Event::Frame { mods: plain, framed: true },
    )
    .into_iter()
    .next()
    .expect("v7 discrete wheel effect");

    let delta = MouseScrollDelta::LineDelta(0.0, -1.0);
    let (dx, dy) = wheel_delta(to_wheel_scroll_delta(delta), 2.0, false, ls_pointer::WHEEL_LINE_POINTS);
    assert_eq!((dx, dy), (v7_wheel.dx, v7_wheel.dy));
    assert_eq!(line_delta_is_notch(delta, false, true), v7_wheel.notch);
    assert!(v7_wheel.notch && !v7_wheel.precise && v7_wheel.phase == GesturePhase::Moved);
    assert_eq!((v7_wheel.ticks.get(), v7_wheel.ticks_x.get()), (Some(-1.0), Some(0.0)));

    // Defensive: a `Finger` source combined with `axis_discrete` stays un-eased.
    assert!(ls_pointer::step(&mut ls, ls_pointer::Event::AxisSource(ls_pointer::AxisSource::Finger)).is_empty());
    assert!(
        ls_pointer::step(
            &mut ls,
            ls_pointer::Event::AxisDiscrete { axis: ls_pointer::Axis::Vertical, discrete: 1 },
        )
        .is_empty()
    );
    let ls_pointer::Effect::Wheel(finger_disc) = ls_pointer::step(
        &mut ls,
        ls_pointer::Event::Frame { mods: plain, framed: true },
    )
    .into_iter()
    .next()
    .expect("finger discrete effect");
    assert!(!finger_disc.notch && finger_disc.source == WheelSourceKind::Known);
}

#[test]
fn wayland_horizontal_axis_value120_and_discrete_populate_ticks_x() {
    let plain = Mods::default();
    let mut ls = ls_pointer::State::default();

    for (v120, expected_dx, expected_ticks_x, expected_notch) in [
        (15, -15.0_f32, -0.125_f32, true),
        (30, -30.0_f32, -0.25_f32, true),
        (60, -60.0_f32, -0.5_f32, true),
        (120, -120.0_f32, -1.0_f32, true),
        (-120, 120.0_f32, 1.0_f32, true),
    ] {
        assert!(ls_pointer::step(&mut ls, ls_pointer::Event::AxisSource(ls_pointer::AxisSource::WheelTilt)).is_empty());
        assert!(
            ls_pointer::step(
                &mut ls,
                ls_pointer::Event::AxisValue120 { axis: ls_pointer::Axis::Horizontal, value120: v120 },
            )
            .is_empty()
        );
        let ls_pointer::Effect::Wheel(ls_wheel) = ls_pointer::step(
            &mut ls,
            ls_pointer::Event::Frame { mods: plain, framed: true },
        )
        .into_iter()
        .next()
        .expect("layer-shell horizontal wheel effect");

        let delta = MouseScrollDelta::LineDelta(value120_to_lines(v120), 0.0);
        let (dx, dy) = wheel_delta(to_wheel_scroll_delta(delta), 2.0, false, ls_pointer::WHEEL_LINE_POINTS);
        assert_eq!((dx, dy), (expected_dx, 0.0));
        assert_eq!((ls_wheel.dx, ls_wheel.dy), (expected_dx, 0.0));
        assert_eq!(ls_wheel.ticks, Some(0.0));
        assert_eq!(ls_wheel.ticks_x, Some(expected_ticks_x));
        assert_eq!(ls_wheel.notch, expected_notch);
        assert!(!ls_wheel.precise);
    }

    assert!(ls_pointer::step(&mut ls, ls_pointer::Event::AxisSource(ls_pointer::AxisSource::WheelTilt)).is_empty());
    assert!(
        ls_pointer::step(
            &mut ls,
            ls_pointer::Event::AxisDiscrete { axis: ls_pointer::Axis::Horizontal, discrete: -1 },
        )
        .is_empty()
    );
    let ls_pointer::Effect::Wheel(v7_horiz) = ls_pointer::step(
        &mut ls,
        ls_pointer::Event::Frame { mods: plain, framed: true },
    )
    .into_iter()
    .next()
    .expect("v7 horizontal wheel effect");
    assert_eq!((v7_horiz.dx, v7_horiz.dy, v7_horiz.ticks.get(), v7_horiz.ticks_x.get()), (ls_pointer::WHEEL_LINE_POINTS, 0.0, Some(0.0), Some(1.0)));
    assert!(v7_horiz.notch && !v7_horiz.precise);
}
