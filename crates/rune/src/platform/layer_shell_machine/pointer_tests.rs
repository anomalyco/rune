//! `wl_pointer` frames through the pointer machine, checked against the units and signs a normal
//! Wayland window gets from winit.

#[test]
fn pointer_buttons_map_linux_codes_like_winit_wayland() {
    use super::button_from_linux;
    use crate::PointerButton;

    assert_eq!(button_from_linux(0x110), PointerButton::Primary);
    assert_eq!(button_from_linux(0x111), PointerButton::Secondary);
    assert_eq!(button_from_linux(0x112), PointerButton::Middle);
    assert_eq!(button_from_linux(0x113), PointerButton::Back);
    assert_eq!(button_from_linux(0x116), PointerButton::Back);
    assert_eq!(button_from_linux(0x114), PointerButton::Forward);
    assert_eq!(button_from_linux(0x115), PointerButton::Forward);
    assert_eq!(button_from_linux(0x117), PointerButton::Other(0x117));
}

#[test]
fn pointer_wheel_value120_and_discrete_match_wayland_window_units_and_signs() {
    use super::{Axis, AxisSource, Effect, Event, State, WHEEL_LINE_POINTS, step};
    use crate::input::host_events::{CompactOptF32, WheelInput, WheelSourceKind};
    use crate::{GesturePhase, Mods};

    let mut state = State::default();
    let plain = Mods::default();

    // Empty wl_pointer.frame (e.g. after motion or button) emits nothing.
    assert!(step(&mut state, Event::Frame { mods: plain, framed: true }).is_empty());

    // v8 mouse wheel: one notch down (value120 = +120) -> -120 window points, whole notch.
    assert!(step(&mut state, Event::AxisSource(AxisSource::Wheel)).is_empty());
    assert!(step(&mut state, Event::AxisValue120 { axis: Axis::Vertical, value120: 120 }).is_empty());
    assert!(step(&mut state, Event::Axis { axis: Axis::Vertical, value: 15.0 }).is_empty());
    let got: Vec<_> = step(&mut state, Event::Frame { mods: plain, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: 0.0, dy: -WHEEL_LINE_POINTS, ticks: CompactOptF32::some(-1.0), ticks_x: CompactOptF32::some(0.0), unrouted_dy: None, page: false, mods: plain, phase: GesturePhase::Moved,
        cancelled: false, precise: false, notch: true, pinch: true, source: WheelSourceKind::HiResWheel,
    })]);

    // Compare directly against a normal window's Linux wheel_delta for LineDelta(0.0, -1.0).
    let win = crate::runtime::wheel_delta(crate::runtime::WheelScrollDelta::Line(0.0, -1.0), 2.0, false, WHEEL_LINE_POINTS);
    assert_eq!(win, (0.0, -WHEEL_LINE_POINTS));

    // Order of axis / value120 / source inside a frame does not matter; upward notch is positive dy.
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: -15.0 });
    step(&mut state, Event::AxisValue120 { axis: Axis::Vertical, value120: -120 });
    step(&mut state, Event::AxisSource(AxisSource::Wheel));
    let got: Vec<_> = step(&mut state, Event::Frame { mods: plain, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: 0.0, dy: WHEEL_LINE_POINTS, ticks: CompactOptF32::some(1.0), ticks_x: CompactOptF32::some(0.0), unrouted_dy: None, page: false, mods: plain, phase: GesturePhase::Moved,
        cancelled: false, precise: false, notch: true, pinch: true, source: WheelSourceKind::HiResWheel,
    })]);

    // High-resolution wheel (quarter detent = 30/120): -30 pt, eases as a wheel notch.
    step(&mut state, Event::AxisSource(AxisSource::Wheel));
    step(&mut state, Event::AxisValue120 { axis: Axis::Vertical, value120: 30 });
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 3.75 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: plain, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: 0.0, dy: -30.0, ticks: CompactOptF32::some(-0.25), ticks_x: CompactOptF32::some(0.0), unrouted_dy: None, page: false, mods: plain, phase: GesturePhase::Moved,
        cancelled: false, precise: false, notch: true, pinch: true, source: WheelSourceKind::HiResWheel,
    })]);

    // Pre-v8 axis_discrete: 1 detent matches value120 = 120.
    step(&mut state, Event::AxisSource(AxisSource::Wheel));
    step(&mut state, Event::AxisDiscrete { axis: Axis::Vertical, discrete: 1 });
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 15.0 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: plain, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: 0.0, dy: -WHEEL_LINE_POINTS, ticks: CompactOptF32::some(-1.0), ticks_x: CompactOptF32::some(0.0), unrouted_dy: None, page: false, mods: plain, phase: GesturePhase::Moved,
        cancelled: false, precise: false, notch: true, pinch: true, source: WheelSourceKind::Known,
    })]);

    // Shift turns a purely vertical wheel horizontal; Ctrl is preserved for pinch-zoom.
    let shift = Mods { shift: true, ..plain };
    step(&mut state, Event::AxisSource(AxisSource::Wheel));
    step(&mut state, Event::AxisValue120 { axis: Axis::Vertical, value120: 120 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: shift, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: -WHEEL_LINE_POINTS, dy: 0.0, ticks: CompactOptF32::some(-1.0), ticks_x: CompactOptF32::some(0.0), unrouted_dy: Some(-WHEEL_LINE_POINTS), page: false, mods: shift, phase: GesturePhase::Moved,
        cancelled: false, precise: false, notch: true, pinch: true, source: WheelSourceKind::HiResWheel,
    })]);

    // WheelTilt horizontal scroll stays horizontal even with Shift held.
    step(&mut state, Event::AxisSource(AxisSource::WheelTilt));
    step(&mut state, Event::AxisValue120 { axis: Axis::Horizontal, value120: -120 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: shift, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: WHEEL_LINE_POINTS, dy: 0.0, ticks: CompactOptF32::some(0.0), ticks_x: CompactOptF32::some(1.0), unrouted_dy: None, page: false, mods: shift, phase: GesturePhase::Moved,
        cancelled: false, precise: false, notch: true, pinch: true, source: WheelSourceKind::HiResWheel,
    })]);
}

#[test]
fn pointer_touchpad_axis_frames_apply_finger_gain_and_track_phases() {
    use super::{Axis, AxisSource, Effect, Event, FINGER_POINTS_PER_AXIS_UNIT, State, step};
    use crate::input::host_events::{CompactOptF32, WheelInput, WheelSourceKind};
    use crate::{GesturePhase, Mods};

    let mut state = State::default();
    let plain = Mods::default();

    // First finger frame begins a phased gesture with 2.5x finger gain and diagonal accumulation.
    step(&mut state, Event::AxisSource(AxisSource::Finger));
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 2.5 });
    step(&mut state, Event::Axis { axis: Axis::Horizontal, value: -1.0 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: plain, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: FINGER_POINTS_PER_AXIS_UNIT as f32,
        dy: (-2.5 * FINGER_POINTS_PER_AXIS_UNIT) as f32,
        ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE, unrouted_dy: None, page: false, mods: plain, phase: GesturePhase::Began, cancelled: false, precise: true, notch: false, pinch: true, source: WheelSourceKind::Known,
    })]);

    // Stopping one axis while the other still moves keeps the gesture Moved.
    step(&mut state, Event::AxisSource(AxisSource::Finger));
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 3.0 });
    step(&mut state, Event::AxisStop { axis: Axis::Horizontal });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: plain, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: 0.0, dy: (-3.0 * FINGER_POINTS_PER_AXIS_UNIT) as f32,
        ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE, unrouted_dy: None, page: false, mods: plain, phase: GesturePhase::Moved, cancelled: false, precise: true, notch: false, pinch: true, source: WheelSourceKind::Known,
    })]);

    // Final axis_stop ends the gesture with zero delta; a duplicate stop while idle emits nothing.
    step(&mut state, Event::AxisStop { axis: Axis::Vertical });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: plain, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: 0.0, dy: 0.0, ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE, unrouted_dy: None, page: false, mods: plain, phase: GesturePhase::Ended, cancelled: false, precise: true, notch: false, pinch: true, source: WheelSourceKind::Unknown,
    })]);
    step(&mut state, Event::AxisStop { axis: Axis::Horizontal });
    assert!(step(&mut state, Event::Frame { mods: plain, framed: true }).is_empty());

    // Wheel axis-only frame between detents uses gain 1.0, stays unphased (Moved), and does not
    // stop the next touchpad scroll from starting with Began.
    step(&mut state, Event::AxisSource(AxisSource::Wheel));
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 5.0 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: plain, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: 0.0, dy: -5.0, ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE, unrouted_dy: None, page: false, mods: plain, phase: GesturePhase::Moved, cancelled: false, precise: true, notch: false, pinch: true, source: WheelSourceKind::Known,
    })]);

    // Continuous source uses the same finger gain and starts with Began; Reset clears active gesture
    // and any pending frame so re-entry starts cleanly with Began.
    step(&mut state, Event::AxisSource(AxisSource::Continuous));
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 1.0 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: plain, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: 0.0, dy: -FINGER_POINTS_PER_AXIS_UNIT as f32,
        ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE, unrouted_dy: None, page: false, mods: plain, phase: GesturePhase::Began, cancelled: false, precise: true, notch: false, pinch: true, source: WheelSourceKind::Known,
    })]);
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 4.0 });
    assert!(step(&mut state, Event::Reset).is_empty());
    assert!(step(&mut state, Event::Frame { mods: plain, framed: true }).is_empty());

    step(&mut state, Event::AxisSource(AxisSource::Finger));
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 1.0 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: plain, framed: true }).into_iter().collect();
    assert_eq!(got[0], Effect::Wheel(WheelInput {
        dx: 0.0, dy: -FINGER_POINTS_PER_AXIS_UNIT as f32,
        ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE, unrouted_dy: None, page: false, mods: plain, phase: GesturePhase::Began, cancelled: false, precise: true, notch: false, pinch: true, source: WheelSourceKind::Known,
    }));

    // Unframed wl_pointer (< v5) uses gain 1.0 and unphased Moved.
    step(&mut state, Event::Reset);
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 15.0 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: plain, framed: false }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: 0.0, dy: -15.0, ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE, unrouted_dy: None, page: false, mods: plain, phase: GesturePhase::Moved, cancelled: false, precise: true, notch: false, pinch: true, source: WheelSourceKind::Unknown,
    })]);
}

#[test]
fn pointer_wheel_and_extra_buttons_drive_runtime_handlers() {
    use super::{Axis, AxisSource, Effect, Event, State, button_from_linux, step};
    use crate::input::host_events::wheel_core;
    use crate::{Cx, El, Env, GesturePhase, Mods, PointerButton, Runtime, WheelEvent, el};

    #[derive(Default)]
    struct S {
        wheels: Vec<WheelEvent>,
        middle: usize,
        side: usize,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(200.0, 200.0)
            .hit()
            .pointer_buttons([PointerButton::Back, PointerButton::Forward])
            .on_wheel(|s: &mut S, ev, _| { s.wheels.push(ev); true })
            .on_middle_press(|s: &mut S| { s.middle += 1; })
            .on_press(|s: &mut S| { s.side += 1; })
    }
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(50.0, 50.0);

    // One wheel notch down reaches on_wheel with -120 pt.
    let mut ptr = State::default();
    step(&mut ptr, Event::AxisSource(AxisSource::Wheel));
    step(&mut ptr, Event::AxisValue120 { axis: Axis::Vertical, value120: 120 });
    for Effect::Wheel(wheel) in step(&mut ptr, Event::Frame { mods: Mods::default(), framed: true }) {
        wheel_core(rt.core_mut(), wheel);
    }
    rt.frame(0.0);
    assert_eq!(rt.state.wheels.len(), 1);
    assert_eq!((rt.state.wheels[0].dx, rt.state.wheels[0].dy), (0.0, -120.0));
    assert_eq!(rt.state.wheels[0].phase, GesturePhase::Moved);
    assert!(!rt.state.wheels[0].precise && rt.state.wheels[0].notch);

    // Middle (0x112) and side buttons (0x113 Back, 0x114 Forward) reach runtime button dispatch.
    let middle = button_from_linux(0x112);
    rt.button_down(50.0, 50.0, middle);
    rt.button_up(50.0, 50.0, middle);
    rt.frame(0.0);
    assert_eq!(rt.state.middle, 1);

    for code in [0x113u32, 0x114] {
        let btn = button_from_linux(code);
        rt.button_down(50.0, 50.0, btn);
        rt.button_up(50.0, 50.0, btn);
        rt.frame(0.0);
    }
    assert_eq!(rt.state.side, 2);
}

#[test]
fn layer_shell_apply_wheel_line_scales_detents_and_keeps_touchpad_points() {
    use super::{Axis, AxisSource, Effect, Event, FINGER_POINTS_PER_AXIS_UNIT, State, apply_wheel_line, step};
    use crate::input::host_events::wheel_core;
    use crate::{App, AppSpec, Cx, El, Env, Mods, col, el};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col().key("list").size(200.0, 200.0).scroll_xy().child(el().size(2000.0, 2000.0)),
        )
    }
    let mut rt = App::new(AppSpec::new("layer-wheel", (200.0, 200.0), || (), view))
        .wheel_line(60.0)
        .wheel_glide(false)
        .headless_runtime((200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);
    let offset = |rt: &crate::Runtime<()>| {
        let id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("list")).unwrap().id;
        let st = rt.core().semantic_view().scroll_state(id).unwrap();
        (st.offset, st.x.offset)
    };

    let mut ptr = State::default();
    let plain = Mods::default();
    // 1. One Wayland v8 wheel notch (value120 = +120) -> exactly 60 pt immediately.
    step(&mut ptr, Event::AxisSource(AxisSource::Wheel));
    step(&mut ptr, Event::AxisValue120 { axis: Axis::Vertical, value120: 120 });
    for Effect::Wheel(wheel) in step(&mut ptr, Event::Frame { mods: plain, framed: true }) {
        let wheel = apply_wheel_line(wheel, rt.wheel_line());
        wheel_core(rt.core_mut(), wheel);
    }
    assert!(!rt.frame(1.0 / 60.0), "wheel_glide(false) lands immediately");
    assert_eq!(offset(&rt), (60.0, 0.0));

    // 2. High-resolution quarter detent (value120 = +30) -> 15 pt.
    step(&mut ptr, Event::AxisSource(AxisSource::Wheel));
    step(&mut ptr, Event::AxisValue120 { axis: Axis::Vertical, value120: 30 });
    for Effect::Wheel(wheel) in step(&mut ptr, Event::Frame { mods: plain, framed: true }) {
        let wheel = apply_wheel_line(wheel, rt.wheel_line());
        wheel_core(rt.core_mut(), wheel);
    }
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(offset(&rt), (75.0, 0.0));

    // 3. Pre-v8 discrete notch with Shift -> 60 pt horizontal, keeping ticks and scaling unrouted_dy.
    let shift = Mods { shift: true, ..plain };
    step(&mut ptr, Event::AxisSource(AxisSource::Wheel));
    step(&mut ptr, Event::AxisDiscrete { axis: Axis::Vertical, discrete: 1 });
    for Effect::Wheel(wheel) in step(&mut ptr, Event::Frame { mods: shift, framed: true }) {
        let wheel = apply_wheel_line(wheel, rt.wheel_line());
        assert_eq!((wheel.dx, wheel.dy, wheel.ticks.get(), wheel.ticks_x.get(), wheel.unrouted_dy, wheel.page), (-60.0, 0.0, Some(-1.0), Some(0.0), Some(-60.0), false));
        wheel_core(rt.core_mut(), wheel);
    }
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(offset(&rt), (75.0, 60.0));

    // 4. Touchpad finger delta keeps exact FINGER_POINTS_PER_AXIS_UNIT (2.5 * 2.5 = 6.25 pt).
    step(&mut ptr, Event::AxisSource(AxisSource::Finger));
    step(&mut ptr, Event::Axis { axis: Axis::Vertical, value: 2.5 });
    for Effect::Wheel(wheel) in step(&mut ptr, Event::Frame { mods: plain, framed: true }) {
        let wheel = apply_wheel_line(wheel, rt.wheel_line());
        assert_eq!(wheel.dy, (-2.5 * FINGER_POINTS_PER_AXIS_UNIT) as f32);
        wheel_core(rt.core_mut(), wheel);
    }
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(offset(&rt), (81.25, 60.0));
}

#[test]
fn wire_axis_values_that_are_not_finite_numbers_never_reach_a_wheel_event() {
    use super::{Axis, AxisSource, CLEAN_WIRE_LIMIT, Effect, Event, FINGER_POINTS_PER_AXIS_UNIT, State, clean_wire, step};
    use crate::Mods;

    let plain = Mods::default();

    // A finite f64 no display can show is clamped; a NaN or an infinity is no motion at all.
    assert_eq!(clean_wire(1e300), CLEAN_WIRE_LIMIT);
    assert_eq!(clean_wire(-1e300), -CLEAN_WIRE_LIMIT);
    assert_eq!(clean_wire(f64::INFINITY), 0.0);
    assert_eq!(clean_wire(f64::NEG_INFINITY), 0.0);
    assert_eq!(clean_wire(f64::NAN), 0.0);
    assert_eq!(clean_wire(12.5), 12.5);
    assert_eq!(clean_wire(-12.5), -12.5);

    // A huge delta arrives at the wheel as the bounded one, with finger gain applied.
    let mut state = State::default();
    step(&mut state, Event::AxisSource(AxisSource::Finger));
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 1e300 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: plain, framed: true }).into_iter().collect();
    let Effect::Wheel(wheel) = got[0];
    assert_eq!(wheel.dy, -CLEAN_WIRE_LIMIT * FINGER_POINTS_PER_AXIS_UNIT as f32);
    assert!(wheel.dy.is_finite() && wheel.dx.is_finite());

    // NaN is no motion at all: nothing reaches the wheel.
    let mut state = State::default();
    step(&mut state, Event::AxisSource(AxisSource::Finger));
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: f64::NAN });
    assert!(step(&mut state, Event::Frame { mods: plain, framed: true }).is_empty());

    // Every non-finite or enormous wire value leaves a finite WheelInput, never a NaN or inf.
    for value in [1e300, -1e300, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e7, 9.5e6] {
        let mut state = State::default();
        step(&mut state, Event::AxisSource(AxisSource::Finger));
        step(&mut state, Event::Axis { axis: Axis::Horizontal, value });
        step(&mut state, Event::Axis { axis: Axis::Vertical, value });
        for effect in step(&mut state, Event::Frame { mods: plain, framed: true }) {
            let Effect::Wheel(wheel) = effect;
            assert!(wheel.dx.is_finite() && wheel.dy.is_finite(), "wire {value} stays finite: {wheel:?}");
            assert!(wheel.ticks.is_none_or(f32::is_finite) && wheel.ticks_x.is_none_or(f32::is_finite) && wheel.unrouted_dy.is_none_or(f32::is_finite));
        }
    }
}

#[test]
fn shift_keeps_finger_and_continuous_scrolls_vertical_and_turns_wheel_notches() {
    use super::{Axis, AxisSource, Effect, Event, FINGER_POINTS_PER_AXIS_UNIT, State, WHEEL_LINE_POINTS, step};
    use crate::input::host_events::{CompactOptF32, WheelInput, WheelSourceKind, wheel_core};
    use crate::{Cx, El, Env, GesturePhase, Mods, Runtime, WheelEvent, col, el};

    let mut state = State::default();
    let shift = Mods { shift: true, ..Mods::default() };

    // Finger vertical swipe with Shift held stays vertical on Began, Moved, and Ended.
    step(&mut state, Event::AxisSource(AxisSource::Finger));
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 2.0 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: shift, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: 0.0, dy: (-2.0 * FINGER_POINTS_PER_AXIS_UNIT) as f32,
        ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE, unrouted_dy: None, page: false, mods: shift, phase: GesturePhase::Began, cancelled: false, precise: true, notch: false, pinch: true, source: WheelSourceKind::Known,
    })]);

    step(&mut state, Event::AxisSource(AxisSource::Finger));
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 1.5 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: shift, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: 0.0, dy: (-1.5 * FINGER_POINTS_PER_AXIS_UNIT) as f32,
        ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE, unrouted_dy: None, page: false, mods: shift, phase: GesturePhase::Moved, cancelled: false, precise: true, notch: false, pinch: true, source: WheelSourceKind::Known,
    })]);

    step(&mut state, Event::AxisSource(AxisSource::Finger));
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 1.0 });
    step(&mut state, Event::AxisStop { axis: Axis::Vertical });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: shift, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: 0.0, dy: (-FINGER_POINTS_PER_AXIS_UNIT) as f32,
        ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE, unrouted_dy: None, page: false, mods: shift, phase: GesturePhase::Ended, cancelled: false, precise: true, notch: false, pinch: true, source: WheelSourceKind::Known,
    })]);

    // A sideways finger swipe with Shift stays horizontal, distinct from the vertical one.
    step(&mut state, Event::AxisSource(AxisSource::Finger));
    step(&mut state, Event::Axis { axis: Axis::Horizontal, value: 2.0 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: shift, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: (-2.0 * FINGER_POINTS_PER_AXIS_UNIT) as f32, dy: 0.0,
        ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE, unrouted_dy: None, page: false, mods: shift, phase: GesturePhase::Began, cancelled: false, precise: true, notch: false, pinch: true, source: WheelSourceKind::Known,
    })]);
    step(&mut state, Event::Reset);

    // Continuous vertical scroll with Shift also stays vertical.
    step(&mut state, Event::AxisSource(AxisSource::Continuous));
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 2.0 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: shift, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: 0.0, dy: (-2.0 * FINGER_POINTS_PER_AXIS_UNIT) as f32,
        ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE, unrouted_dy: None, page: false, mods: shift, phase: GesturePhase::Began, cancelled: false, precise: true, notch: false, pinch: true, source: WheelSourceKind::Known,
    })]);
    step(&mut state, Event::Reset);

    // Mouse-wheel notch (value120 = -120) still turns horizontal to (120.0, 0.0).
    step(&mut state, Event::AxisSource(AxisSource::Wheel));
    step(&mut state, Event::AxisValue120 { axis: Axis::Vertical, value120: -120 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: shift, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: WHEEL_LINE_POINTS, dy: 0.0,
        ticks: CompactOptF32::some(1.0), ticks_x: CompactOptF32::some(0.0), unrouted_dy: Some(WHEEL_LINE_POINTS), page: false, mods: shift, phase: GesturePhase::Moved, cancelled: false, precise: false, notch: true, pinch: true, source: WheelSourceKind::HiResWheel,
    })]);

    // Wheel axis-only frame between detents (unphased) still turns horizontal.
    step(&mut state, Event::AxisSource(AxisSource::Wheel));
    step(&mut state, Event::Axis { axis: Axis::Vertical, value: 5.0 });
    let got: Vec<_> = step(&mut state, Event::Frame { mods: shift, framed: true }).into_iter().collect();
    assert_eq!(got, [Effect::Wheel(WheelInput {
        dx: -5.0, dy: 0.0,
        ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE, unrouted_dy: Some(-5.0), page: false, mods: shift, phase: GesturePhase::Moved, cancelled: false, precise: true, notch: false, pinch: true, source: WheelSourceKind::Known,
    })]);

    // Through wheel_core, on_wheel distinguishes vertical vs sideways finger swipes with Shift,
    // while an unhandled vertical finger swipe with Shift still falls through to shift_scroll_delta.
    #[derive(Default)]
    struct S {
        seen: Vec<(f32, f32, bool)>,
        consume: bool,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 200.0).child(
            col().key("list").size(200.0, 200.0).scroll_xy()
                .on_wheel(|s: &mut S, ev: WheelEvent, _| {
                    s.seen.push((ev.dx, ev.dy, ev.mods.shift));
                    s.consume
                })
                .child(el().size(2000.0, 2000.0)),
        )
    }
    let mut rt = Runtime::new(S { seen: Vec::new(), consume: true }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    let mut ptr = State::default();
    step(&mut ptr, Event::AxisSource(AxisSource::Finger));
    step(&mut ptr, Event::Axis { axis: Axis::Vertical, value: 2.0 });
    for Effect::Wheel(w) in step(&mut ptr, Event::Frame { mods: shift, framed: true }) {
        wheel_core(rt.core_mut(), w);
    }
    step(&mut ptr, Event::AxisStop { axis: Axis::Vertical });
    for Effect::Wheel(w) in step(&mut ptr, Event::Frame { mods: shift, framed: true }) {
        wheel_core(rt.core_mut(), w);
    }
    step(&mut ptr, Event::AxisSource(AxisSource::Finger));
    step(&mut ptr, Event::Axis { axis: Axis::Horizontal, value: 2.0 });
    for Effect::Wheel(w) in step(&mut ptr, Event::Frame { mods: shift, framed: true }) {
        wheel_core(rt.core_mut(), w);
    }
    step(&mut ptr, Event::AxisStop { axis: Axis::Horizontal });
    for Effect::Wheel(w) in step(&mut ptr, Event::Frame { mods: shift, framed: true }) {
        wheel_core(rt.core_mut(), w);
    }
    rt.frame(1.0 / 60.0);
    let finger_2 = 2.0 * FINGER_POINTS_PER_AXIS_UNIT;
    assert_eq!(rt.state.seen[0], (0.0, -finger_2 as f32, true));
    assert_eq!(rt.state.seen[2], (-finger_2 as f32, 0.0, true));

    // When on_wheel declines, shift_scroll_delta still decides how the scroller moves.
    rt.state.consume = false;
    step(&mut ptr, Event::AxisSource(AxisSource::Finger));
    step(&mut ptr, Event::Axis { axis: Axis::Vertical, value: 2.0 });
    for Effect::Wheel(w) in step(&mut ptr, Event::Frame { mods: shift, framed: true }) {
        wheel_core(rt.core_mut(), w);
    }
    rt.frame(1.0 / 60.0);
    let id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("list")).unwrap().id;
    let st = rt.core().semantic_view().scroll_state(id).unwrap();
    if crate::runtime::SHIFT_TURNS_WHEEL {
        assert_eq!((st.offset, st.x.offset), (0.0, finger_2));
    } else {
        assert_eq!((st.offset, st.x.offset), (finger_2, 0.0));
    }
}

#[test]
fn pointer_horizontal_value120_and_discrete_populate_ticks_x_and_preserve_under_wheel_line() {
    use super::{Axis, AxisSource, Effect, Event, State, WHEEL_LINE_POINTS, apply_wheel_line, step};
    use crate::{GesturePhase, Mods};

    let mut state = State::default();
    let plain = Mods::default();

    // Whole & fractional horizontal value120 detents (positive wire = scroll right = negative dx/ticks_x).
    for (v120, want_dx, want_ticks_x, want_notch) in [
        (120, -WHEEL_LINE_POINTS, -1.0_f32, true),
        (-120, WHEEL_LINE_POINTS, 1.0_f32, true),
        (30, -30.0_f32, -0.25_f32, true),
    ] {
        step(&mut state, Event::AxisSource(AxisSource::WheelTilt));
        step(&mut state, Event::AxisValue120 { axis: Axis::Horizontal, value120: v120 });
        let Effect::Wheel(w) = step(&mut state, Event::Frame { mods: plain, framed: true })
            .into_iter()
            .next()
            .expect("horizontal value120 effect");
        assert_eq!((w.dx, w.dy, w.ticks.get(), w.ticks_x.get(), w.unrouted_dy, w.notch, w.precise, w.phase), (
            want_dx, 0.0, Some(0.0), Some(want_ticks_x), None, want_notch, false, GesturePhase::Moved,
        ));
        // apply_wheel_line scales dx without altering ticks_x.
        let scaled = apply_wheel_line(w, Some(60.0));
        assert_eq!((scaled.dx, scaled.ticks.get(), scaled.ticks_x.get()), (want_dx * 0.5, Some(0.0), Some(want_ticks_x)));
    }

    // Pre-v8 horizontal axis_discrete: 1 detent right (-1.0) and -2 detents left (+2.0).
    for (discrete, want_dx, want_ticks_x) in [(1, -WHEEL_LINE_POINTS, -1.0_f32), (-2, 2.0 * WHEEL_LINE_POINTS, 2.0_f32)] {
        step(&mut state, Event::AxisSource(AxisSource::WheelTilt));
        step(&mut state, Event::AxisDiscrete { axis: Axis::Horizontal, discrete });
        let Effect::Wheel(w) = step(&mut state, Event::Frame { mods: plain, framed: true })
            .into_iter()
            .next()
            .expect("horizontal discrete effect");
        assert_eq!((w.dx, w.dy, w.ticks.get(), w.ticks_x.get(), w.notch, w.precise), (
            want_dx, 0.0, Some(0.0), Some(want_ticks_x), true, false,
        ));
    }
}
