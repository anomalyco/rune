//! Tests and vendored-winit guards for Linux Wayland top-level `wl_pointer::axis_value120`
//! high-resolution mouse wheel support and v7 fallback (#5055).

use crate::input::host_events::{CompactOptF32, WheelInput, WheelOutcome, line_delta_is_notch, wheel_core};
use crate::platform::layer_shell_machine::pointer as ls_pointer;
use crate::runtime::wheel_delta;
use crate::{Cx, El, Env, GesturePhase, Mods, Runtime, ScrollSpec, col, el};
use winit::event::MouseScrollDelta;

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
        (15, -15.0_f32, -0.125_f32, false),
        (30, -30.0_f32, -0.25_f32, false),
        (60, -60.0_f32, -0.5_f32, false),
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
        let (dx, dy) = wheel_delta(delta, 2.0, false, ls_pointer::WHEEL_LINE_POINTS);
        let notch = line_delta_is_notch(delta, false, true);

        assert_eq!((dx, dy), (0.0, expected_dy), "value120={v120} window-point delta");
        assert_eq!((dx, dy), (ls_wheel.dx, ls_wheel.dy), "value120={v120} must match layer-shell delta");
        assert_eq!(notch, expected_notch, "value120={v120} notch classification");
        assert_eq!(notch, ls_wheel.notch, "value120={v120} must match layer-shell notch");
        assert_eq!(ls_wheel.ticks, Some(expected_ticks), "value120={v120} ticks");
        assert_eq!(ls_wheel.ticks_x, Some(0.0), "value120={v120} vertical detent keeps ticks_x=0");
        assert!(!ls_wheel.precise);
        assert_eq!(ls_wheel.phase, GesturePhase::Moved);
    }

    // Sub-detent (`15`, `30`, `60`) moves 1:1 immediately in a top-level runtime, while a whole
    // detent (`120`) glides on `WheelCurve`.
    let mut rt = scroll_rt();
    for (v120, expected_total) in [(15, 15.0_f64), (30, 45.0_f64), (60, 105.0_f64)] {
        let lines = value120_to_lines(v120);
        let delta = MouseScrollDelta::LineDelta(0.0, lines);
        let (dx, dy) = wheel_delta(delta, 2.0, false, ls_pointer::WHEEL_LINE_POINTS);
        let notch = line_delta_is_notch(delta, false, true);
        assert!(!notch);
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
                    pinch: true,
                },
            ),
            WheelOutcome::Scrolled,
        );
        assert!(!rt.frame(1.0 / 60.0), "fractional value120={v120} must land 1:1 without glide");
        assert!((scroll_y(&rt) - expected_total).abs() < 1e-3, "after value120={v120}: {}", scroll_y(&rt));
    }

    // A fresh notched wheel run (outside `RUN_IDLE` of the preceding fractional sub-detent run,
    // which intentionally stays `Precise` for free-spinning wheels) glides on `WheelCurve`.
    let mut rt_notch = scroll_rt();
    let lines = value120_to_lines(120);
    let delta = MouseScrollDelta::LineDelta(0.0, lines);
    let (dx, dy) = wheel_delta(delta, 2.0, false, ls_pointer::WHEEL_LINE_POINTS);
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
                pinch: true,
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
    let (dx, dy) = wheel_delta(delta, 2.0, false, ls_pointer::WHEEL_LINE_POINTS);
    assert_eq!((dx, dy), (v7_wheel.dx, v7_wheel.dy));
    assert_eq!(line_delta_is_notch(delta, false, true), v7_wheel.notch);
    assert!(v7_wheel.notch && !v7_wheel.precise && v7_wheel.phase == GesturePhase::Moved);
    assert_eq!((v7_wheel.ticks.get(), v7_wheel.ticks_x.get()), (Some(-1.0), Some(0.0)));
}

#[test]
fn wayland_horizontal_axis_value120_and_discrete_populate_ticks_x() {
    let plain = Mods::default();
    let mut ls = ls_pointer::State::default();

    for (v120, expected_dx, expected_ticks_x, expected_notch) in [
        (15, -15.0_f32, -0.125_f32, false),
        (30, -30.0_f32, -0.25_f32, false),
        (60, -60.0_f32, -0.5_f32, false),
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
        let (dx, dy) = wheel_delta(delta, 2.0, false, ls_pointer::WHEEL_LINE_POINTS);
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

#[test]
fn vendored_winit_wayland_axis_value120_guards_and_patch() {
    let axis_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/wayland/seat/pointer/axis_value120.rs"
    ))
    .expect("read vendor/winit Wayland axis_value120.rs");

    assert!(
        axis_rs.contains("pub struct HighResAxisState")
            && axis_rs.contains("wl_pointer::Event::AxisValue120")
            && axis_rs.contains("pub(crate) fn value120_to_lines")
            && axis_rs.contains("pub(crate) fn translate_axis_frame")
            && axis_rs.contains("Some(AxisSource::Wheel | AxisSource::WheelTilt)")
            && axis_rs.contains("delegate_dispatch!(WinitState: [WlSeat: HighResSeatData] => HighResAxisState)")
            && axis_rs.contains("delegate_dispatch!(WinitState: [WlPointer: HighResPointerData] => HighResAxisState)"),
        "axis_value120.rs must bind companion v8 wl_seat/wl_pointer, handle AxisValue120, keep Wheel/WheelTilt unphased, and register Dispatch",
    );

    let pointer_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/wayland/seat/pointer/mod.rs"
    ))
    .expect("read vendor/winit Wayland seat/pointer/mod.rs");
    assert!(
        pointer_rs.contains("pub mod axis_value120;")
            && pointer_rs.contains("let has_high_res_pointer = seat_state.has_high_res_pointer;")
            && pointer_rs.contains("if has_high_res_pointer {")
            && pointer_rs.contains("translate_axis_frame("),
        "seat/pointer/mod.rs must delegate v5-v7 fallback to translate_axis_frame and skip v7 Axis when companion v8 pointer is active",
    );

    let seat_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/wayland/seat/mod.rs"
    ))
    .expect("read vendor/winit Wayland seat/mod.rs");
    assert!(
        seat_rs.contains("pub use pointer::axis_value120::HighResAxisState;")
            && seat_rs.contains("pub(crate) has_high_res_pointer: bool"),
        "seat/mod.rs must re-export HighResAxisState and track has_high_res_pointer on WinitSeatState",
    );

    let state_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/wayland/state.rs"
    ))
    .expect("read vendor/winit Wayland state.rs");
    assert!(
        state_rs.contains("pub high_res_axis: HighResAxisState")
            && state_rs.contains("HighResAxisState::new(globals, queue_handle, &v7_seats)")
            && state_rs.contains("sctk::registry_handlers![OutputState, SeatState, HighResAxisState]"),
        "state.rs must construct HighResAxisState on WinitState::new and register it in registry_handlers!",
    );

    let patch = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit.patch"
    ))
    .expect("read vendor/winit.patch");
    assert!(
        patch.contains("axis_value120.rs")
            && patch.contains("HighResAxisState")
            && patch.contains("AxisValue120")
            && patch.contains("translate_axis_frame"),
        "vendor/winit.patch must record the Wayland wl_pointer::axis_value120 changes",
    );
}
