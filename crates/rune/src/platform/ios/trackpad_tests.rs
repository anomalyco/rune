use std::f64::consts::{FRAC_PI_2, FRAC_PI_4};

use crate::{
    App, AppSpec, Cx, El, Env, GesturePhase, MagnifyEvent, Mods, RotateEvent, Runtime, ScrollSpec,
    WheelEvent, col, el,
};

use super::hover::{
    RawUiHoverTelemetry, UI_GESTURE_STATE_BEGAN, UI_GESTURE_STATE_CANCELLED,
    UI_GESTURE_STATE_CHANGED, UI_GESTURE_STATE_ENDED, UI_GESTURE_STATE_FAILED,
    UI_GESTURE_STATE_POSSIBLE,
};
use super::keys::UI_KEY_MODIFIER_SHIFT;
use super::machine::{self, Effect, Event, LinkState, State};
use super::trackpad::{
    LINE_POINTS, RawTrackpadEvent, TrackpadDispatchState, TrackpadOutput, TrackpadRecognizerKind,
    TrackpadState, UI_EVENT_TYPE_SCROLL, UI_EVENT_TYPE_TRANSFORM, UI_SCROLL_TYPE_MASK_CONTINUOUS,
    UI_SCROLL_TYPE_MASK_DISCRETE, apply_trackpad_output, should_receive_event_type,
};

const DT: f64 = 1.0 / 60.0;

fn cont(raw_state: isize, x: f32, y: f32, tx: f64, ty: f64) -> RawTrackpadEvent {
    RawTrackpadEvent::ContinuousScroll {
        raw_state,
        x,
        y,
        translation_x: tx,
        translation_y: ty,
        modifier_flags: None,
    }
}

fn disc(
    raw_state: isize,
    x: f32,
    y: f32,
    tx: f64,
    ty: f64,
    modifier_flags: Option<isize>,
) -> RawTrackpadEvent {
    RawTrackpadEvent::DiscreteScroll {
        raw_state,
        x,
        y,
        translation_x: tx,
        translation_y: ty,
        modifier_flags,
    }
}

fn pinch(raw_state: isize, x: f32, y: f32, scale: f64) -> RawTrackpadEvent {
    RawTrackpadEvent::Pinch { raw_state, x, y, scale }
}

fn rot(raw_state: isize, x: f32, y: f32, rotation_rad: f64) -> RawTrackpadEvent {
    RawTrackpadEvent::Rotate { raw_state, x, y, rotation_rad }
}

fn step_machine(state: &mut State, event: Event) -> Vec<Effect> {
    machine::step(state, event).into_iter().collect()
}

fn attached_idle_state() -> State {
    let mut s = State::default();
    let _ = step_machine(
        &mut s,
        Event::WindowAttached {
            viewport: (390.0, 844.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    let _ = step_machine(&mut s, Event::frame_done(false, None));
    assert_eq!(s.link, LinkState::Stopped);
    s
}

fn step_tp(tp: &mut TrackpadState, raw: RawTrackpadEvent) -> Vec<TrackpadOutput> {
    tp.step(raw).into_iter().collect()
}

fn apply_raw<S: 'static>(
    rt: &mut Runtime<S>,
    tp: &mut TrackpadState,
    dispatch: &mut TrackpadDispatchState,
    raw: RawTrackpadEvent,
    mods: Mods,
) {
    for output in tp.step(raw) {
        rt.with_scoped_driver(|core, app| {
            apply_trackpad_output(core, &*app, output, mods, dispatch);
        });
    }
}

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let core = rt.core();
    let i = core
        .tree
        .nodes
        .iter()
        .position(|n| n.named(key))
        .unwrap_or_else(|| panic!("no scroll node named {key}"));
    let id = core.tree.nodes[i].id;
    let st = core
        .semantic_view()
        .scroll_state(id)
        .unwrap_or_else(|| panic!("no scroll state for {key}"));
    (st.offset, st.x.offset)
}

fn settle<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) -> usize {
    for i in 1..=max_frames {
        if !rt.frame(DT) {
            return i;
        }
    }
    panic!("runtime never settled within {max_frames} frames");
}

#[test]
fn event_type_constants_state_gate_and_non_finite_guards() {
    assert_eq!(UI_EVENT_TYPE_SCROLL, 10);
    assert_eq!(UI_EVENT_TYPE_TRANSFORM, 14);
    assert_eq!(UI_SCROLL_TYPE_MASK_DISCRETE, 1);
    assert_eq!(UI_SCROLL_TYPE_MASK_CONTINUOUS, 2);
    assert_eq!(LINE_POINTS, 40.0);

    // Delegate strictly accepts UIEventTypeScroll for scroll and UIEventTypeTransform for transform.
    for raw in [-1, 0, 1, 2, 3, 11, 14, 99] {
        assert!(!should_receive_event_type(TrackpadRecognizerKind::Scroll, raw));
    }
    assert!(should_receive_event_type(TrackpadRecognizerKind::Scroll, UI_EVENT_TYPE_SCROLL));

    for raw in [-1, 0, 1, 2, 3, 10, 11, 99] {
        assert!(!should_receive_event_type(TrackpadRecognizerKind::Transform, raw));
    }
    assert!(should_receive_event_type(TrackpadRecognizerKind::Transform, UI_EVENT_TYPE_TRANSFORM));

    // Possible, Failed, unknown states, and stray Changed/Ended/Cancelled while idle emit nothing.
    let mut tp = TrackpadState::default();
    for raw_state in [
        UI_GESTURE_STATE_POSSIBLE,
        UI_GESTURE_STATE_CHANGED,
        UI_GESTURE_STATE_ENDED,
        UI_GESTURE_STATE_CANCELLED,
        UI_GESTURE_STATE_FAILED,
        99,
    ] {
        assert!(step_tp(&mut tp, cont(raw_state, 50.0, 50.0, 10.0, -20.0)).is_empty());
        assert!(step_tp(&mut tp, disc(raw_state, 50.0, 50.0, 0.0, -40.0, None)).is_empty());
        assert!(step_tp(&mut tp, pinch(raw_state, 50.0, 50.0, 1.5)).is_empty());
        assert!(step_tp(&mut tp, rot(raw_state, 50.0, 50.0, 0.5)).is_empty());
    }

    // Non-positive and non-finite pinch scales are rejected without starting or poisoning state.
    for bad_scale in [0.0, -0.5, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(step_tp(&mut tp, pinch(UI_GESTURE_STATE_BEGAN, 10.0, 20.0, bad_scale)).is_empty());
    }
    // Non-finite points and translations/rotations are rejected cleanly.
    assert!(step_tp(&mut tp, cont(UI_GESTURE_STATE_BEGAN, f32::NAN, 10.0, 0.0, -10.0)).is_empty());
    assert!(step_tp(&mut tp, cont(UI_GESTURE_STATE_BEGAN, 10.0, 10.0, f64::INFINITY, 0.0)).is_empty());
    assert!(step_tp(&mut tp, rot(UI_GESTURE_STATE_BEGAN, 10.0, 10.0, f64::NAN)).is_empty());
}

#[test]
fn cumulative_telescoping_math_nonzero_began_and_overlapping_began_cancellation() {
    let mut tp = TrackpadState::default();

    // 1. Continuous scroll with non-zero opening delta telescopes cleanly to final cumulative value.
    let mut sum_x = 0.0f32;
    let mut sum_y = 0.0f32;
    let open = step_tp(&mut tp, cont(UI_GESTURE_STATE_BEGAN, 40.0, 60.0, 5.5, -12.25));
    assert_eq!(open.len(), 2, "non-zero Began must emit Began(0,0) + Moved(dx,dy)");
    assert_eq!(
        open[0],
        TrackpadOutput::ContinuousScroll {
            x: 40.0,
            y: 60.0,
            dx: 0.0,
            dy: 0.0,
            phase: GesturePhase::Began,
            cancelled: false,
            mods: None,
        }
    );
    if let TrackpadOutput::ContinuousScroll { dx, dy, phase, .. } = open[1] {
        assert_eq!(phase, GesturePhase::Moved);
        sum_x += dx;
        sum_y += dy;
    } else {
        panic!("expected ContinuousScroll Moved");
    }

    for (tx, ty) in [(18.25, -35.75), (31.0, -70.5)] {
        for out in step_tp(&mut tp, cont(UI_GESTURE_STATE_CHANGED, 40.0, 60.0, tx, ty)) {
            if let TrackpadOutput::ContinuousScroll { dx, dy, phase, .. } = out {
                assert_eq!(phase, GesturePhase::Moved);
                sum_x += dx;
                sum_y += dy;
            }
        }
    }
    // Non-cancelled Ended with residual delta emits final Moved BEFORE Ended(0,0,false).
    let end = step_tp(&mut tp, cont(UI_GESTURE_STATE_ENDED, 40.0, 60.0, 40.0, -90.0));
    assert_eq!(end.len(), 2);
    if let TrackpadOutput::ContinuousScroll { dx, dy, phase, .. } = end[0] {
        assert_eq!(phase, GesturePhase::Moved);
        sum_x += dx;
        sum_y += dy;
    }
    assert_eq!(
        end[1],
        TrackpadOutput::ContinuousScroll {
            x: 40.0,
            y: 60.0,
            dx: 0.0,
            dy: 0.0,
            phase: GesturePhase::Ended,
            cancelled: false,
            mods: None,
        }
    );
    assert!((sum_x - 40.0).abs() < 1e-5, "sum_x={sum_x}");
    assert!((sum_y + 90.0).abs() < 1e-5, "sum_y={sum_y}");

    // 2. Pinch telescoping product: (1 + d0)(1 + d1)(1 + d2) == final_scale.
    let mut product = 1.0f64;
    for (st, sc) in [
        (UI_GESTURE_STATE_BEGAN, 1.2),
        (UI_GESTURE_STATE_CHANGED, 1.5),
        (UI_GESTURE_STATE_CHANGED, 0.0), // invalid mid-gesture sample ignored safely
        (UI_GESTURE_STATE_ENDED, 2.4),
    ] {
        for out in step_tp(&mut tp, pinch(st, 20.0, 30.0, sc)) {
            if let TrackpadOutput::Pinch { delta, phase: GesturePhase::Moved, .. } = out {
                product *= 1.0 + f64::from(delta);
            }
        }
    }
    assert!((product - 2.4).abs() < 1e-5, "pinch product={product}");

    // 3. Rotate: UIKit CW radians -> Rune CCW degrees, telescoping sum == -final_rad.to_degrees().
    let mut sum_deg = 0.0f32;
    for (st, rad) in [
        (UI_GESTURE_STATE_BEGAN, FRAC_PI_4),
        (UI_GESTURE_STATE_CHANGED, FRAC_PI_2),
        (UI_GESTURE_STATE_ENDED, -FRAC_PI_4),
    ] {
        for out in step_tp(&mut tp, rot(st, 25.0, 35.0, rad)) {
            if let TrackpadOutput::Rotate { degrees, phase: GesturePhase::Moved, .. } = out {
                sum_deg += degrees;
            }
        }
    }
    assert!((sum_deg - 45.0).abs() < 1e-4, "expected +45 deg CCW, got {sum_deg}");

    // 4. Overlapping Began while active cancels prior gesture at last_pos before starting fresh.
    let _ = step_tp(&mut tp, pinch(UI_GESTURE_STATE_BEGAN, 10.0, 15.0, 1.0));
    let overlap = step_tp(&mut tp, pinch(UI_GESTURE_STATE_BEGAN, 80.0, 90.0, 1.25));
    assert_eq!(
        overlap,
        vec![
            TrackpadOutput::Pinch { x: 10.0, y: 15.0, delta: 0.0, phase: GesturePhase::Ended, cancelled: true },
            TrackpadOutput::Pinch { x: 80.0, y: 90.0, delta: 0.0, phase: GesturePhase::Began, cancelled: false },
            TrackpadOutput::Pinch { x: 80.0, y: 90.0, delta: 0.25, phase: GesturePhase::Moved, cancelled: false },
        ]
    );
    // Cancelled pinch discards residual delta and emits Ended(0.0, true).
    assert_eq!(
        step_tp(&mut tp, pinch(UI_GESTURE_STATE_CANCELLED, 80.0, 90.0, 3.0)),
        vec![TrackpadOutput::Pinch {
            x: 80.0,
            y: 90.0,
            delta: 0.0,
            phase: GesturePhase::Ended,
            cancelled: true,
        }]
    );

    // 5. Discrete scroll emits unphased non-zero deltas only; zero Began/Ended emit nothing.
    assert!(step_tp(&mut tp, disc(UI_GESTURE_STATE_BEGAN, 10.0, 10.0, 0.0, 0.0, None)).is_empty());
    assert_eq!(
        step_tp(&mut tp, disc(UI_GESTURE_STATE_CHANGED, 10.0, 10.0, 0.0, -40.0, None)),
        vec![TrackpadOutput::DiscreteScroll {
            x: 10.0,
            y: 10.0,
            dx: 0.0,
            dy: -40.0,
            mods: None,
        }]
    );
    assert!(step_tp(&mut tp, disc(UI_GESTURE_STATE_ENDED, 10.0, 10.0, 0.0, -40.0, None)).is_empty());
}

#[test]
fn machine_wakes_idle_display_link_and_cancels_on_detach_background_and_destroy() {
    let mut s = attached_idle_state();
    let fx = step_machine(&mut s, Event::Trackpad(cont(UI_GESTURE_STATE_BEGAN, 100.0, 200.0, 0.0, -10.0)));
    assert_eq!(s.link, LinkState::Running);
    assert!(fx.contains(&Effect::StartDisplayLink));
    assert!(matches!(
        fx.first(),
        Some(Effect::Trackpad(TrackpadOutput::ContinuousScroll { phase: GesturePhase::Began, .. }))
    ));

    for teardown in [Event::WindowDetached, Event::Backgrounded, Event::Destroy] {
        let mut s = attached_idle_state();
        let _ = step_machine(&mut s, Event::Trackpad(cont(UI_GESTURE_STATE_BEGAN, 10.0, 20.0, 0.0, 0.0)));
        let _ = step_machine(&mut s, Event::Trackpad(pinch(UI_GESTURE_STATE_BEGAN, 30.0, 40.0, 1.0)));
        let _ = step_machine(&mut s, Event::Trackpad(rot(UI_GESTURE_STATE_BEGAN, 50.0, 60.0, 0.0)));
        let fx = step_machine(&mut s, teardown.clone());
        assert!(
            fx.contains(&Effect::Trackpad(TrackpadOutput::ContinuousScroll {
                x: 10.0,
                y: 20.0,
                dx: 0.0,
                dy: 0.0,
                phase: GesturePhase::Ended,
                cancelled: true,
                mods: None,
            })),
            "{teardown:?} must cancel active continuous scroll"
        );
        assert!(
            fx.contains(&Effect::Trackpad(TrackpadOutput::Pinch {
                x: 30.0,
                y: 40.0,
                delta: 0.0,
                phase: GesturePhase::Ended,
                cancelled: true,
            })),
            "{teardown:?} must cancel active pinch"
        );
        assert!(
            fx.contains(&Effect::Trackpad(TrackpadOutput::Rotate {
                x: 50.0,
                y: 60.0,
                degrees: 0.0,
                phase: GesturePhase::Ended,
                cancelled: true,
            })),
            "{teardown:?} must cancel active rotate"
        );

        let after = step_machine(
            &mut s,
            Event::Trackpad(cont(UI_GESTURE_STATE_BEGAN, 10.0, 20.0, 0.0, -10.0)),
        );
        assert!(after.is_empty(), "{teardown:?}: follow-up trackpad event must be ignored");
        assert_eq!(s.link, LinkState::Stopped);
    }
}

fn vertical_list_view(_: &(), _: &mut Cx<()>) -> El {
    col().size(300.0, 300.0).child(
        col()
            .key("list")
            .size(300.0, 300.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().w_full().h(3000.0)),
    )
}

#[test]
fn runtime_continuous_scroll_rubber_band_momentum_coast_catch_and_opt_out() {
    let spec = AppSpec::new("ios-tp", (300.0, 300.0), || (), vertical_list_view);
    let mut rt = App::new(spec)
        .trackpad_momentum(true)
        .headless_runtime((300.0, 300.0), Env::new(true, 3.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    let mut tp = TrackpadState::default();
    let mut dp = TrackpadDispatchState::default();
    // 1. Pull down past top edge -> elastic rubber-band (< 0.0) and rebound back to 0.0 on lift.
    apply_raw(&mut rt, &mut tp, &mut dp, cont(UI_GESTURE_STATE_BEGAN, 150.0, 150.0, 0.0, 80.0), Mods::default());
    let stretched = scroll_offset(&rt, "list").0;
    assert!(stretched < -1.0, "expected elastic rubber-band at top edge, got {stretched}");
    apply_raw(&mut rt, &mut tp, &mut dp, cont(UI_GESTURE_STATE_ENDED, 150.0, 150.0, 0.0, 80.0), Mods::default());
    settle(&mut rt, 120);
    assert!(scroll_offset(&rt, "list").0.abs() < 0.5, "rubber-band must rebound to 0");

    // 2. Fast upward flick -> coasts after lift; mid-coast Began catches momentum immediately.
    apply_raw(&mut rt, &mut tp, &mut dp, cont(UI_GESTURE_STATE_BEGAN, 150.0, 150.0, 0.0, 0.0), Mods::default());
    for step_i in 1..=3 {
        rt.frame(DT);
        apply_raw(
            &mut rt,
            &mut tp,
            &mut dp,
            cont(UI_GESTURE_STATE_CHANGED, 150.0, 150.0, 0.0, -40.0 * f64::from(step_i)),
            Mods::default(),
        );
    }
    rt.frame(DT);
    apply_raw(&mut rt, &mut tp, &mut dp, cont(UI_GESTURE_STATE_ENDED, 150.0, 150.0, 0.0, -120.0), Mods::default());
    let at_lift = scroll_offset(&rt, "list").0;
    assert!((at_lift - 120.0).abs() < 1.0, "expected ~120 at lift, got {at_lift}");
    assert!(rt.frame(DT), "momentum coast must keep animating after flick");
    assert!(rt.frame(DT));
    let coasted = scroll_offset(&rt, "list").0;
    assert!(coasted > at_lift + 10.0, "expected momentum coast past {at_lift}, got {coasted}");

    // Touching down mid-coast catches and halts deceleration immediately.
    apply_raw(&mut rt, &mut tp, &mut dp, cont(UI_GESTURE_STATE_BEGAN, 150.0, 150.0, 0.0, 0.0), Mods::default());
    let caught = scroll_offset(&rt, "list").0;
    let _ = rt.frame(DT);
    assert!((scroll_offset(&rt, "list").0 - caught).abs() < 0.1, "mid-coast Began must stop coast");
    apply_raw(&mut rt, &mut tp, &mut dp, cont(UI_GESTURE_STATE_ENDED, 150.0, 150.0, 0.0, 0.0), Mods::default());

    // 3. App::trackpad_momentum(false) opts out: no rubber-band and no post-lift momentum coast.
    let spec_off = AppSpec::new("ios-tp-off", (300.0, 300.0), || (), vertical_list_view);
    let mut rt_off = App::new(spec_off)
        .trackpad_momentum(false)
        .headless_runtime((300.0, 300.0), Env::new(true, 3.0));
    assert!(!rt_off.trackpad_momentum());
    rt_off.frame(0.0);

    let mut tp_off = TrackpadState::default();
    let mut dp_off = TrackpadDispatchState::default();
    apply_raw(&mut rt_off, &mut tp_off, &mut dp_off, cont(UI_GESTURE_STATE_BEGAN, 150.0, 150.0, 0.0, 80.0), Mods::default());
    assert_eq!(scroll_offset(&rt_off, "list").0, 0.0, "opt-out must clamp at top edge");
    apply_raw(&mut rt_off, &mut tp_off, &mut dp_off, cont(UI_GESTURE_STATE_ENDED, 150.0, 150.0, 0.0, 80.0), Mods::default());

    apply_raw(&mut rt_off, &mut tp_off, &mut dp_off, cont(UI_GESTURE_STATE_BEGAN, 150.0, 150.0, 0.0, 0.0), Mods::default());
    for step_i in 1..=3 {
        rt_off.frame(DT);
        apply_raw(
            &mut rt_off,
            &mut tp_off,
            &mut dp_off,
            cont(UI_GESTURE_STATE_CHANGED, 150.0, 150.0, 0.0, -40.0 * f64::from(step_i)),
            Mods::default(),
        );
    }
    rt_off.frame(DT);
    apply_raw(&mut rt_off, &mut tp_off, &mut dp_off, cont(UI_GESTURE_STATE_ENDED, 150.0, 150.0, 0.0, -120.0), Mods::default());
    let lift_off = scroll_offset(&rt_off, "list").0;
    let _ = rt_off.frame(DT);
    let _ = rt_off.frame(DT);
    assert!((scroll_offset(&rt_off, "list").0 - lift_off).abs() < 0.1, "opt-out must not coast");
}

#[derive(Default)]
struct DiscreteState {
    x_wheel: bool,
    wheel_events: Vec<WheelEvent>,
}

fn discrete_view(s: &DiscreteState, _cx: &mut Cx<DiscreteState>) -> El {
    col()
        .key("page")
        .size(300.0, 300.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .on_wheel(|st: &mut DiscreteState, ev, _| {
            st.wheel_events.push(ev);
            false
        })
        .child(
            col()
                .key("strip")
                .w_full()
                .h(120.0)
                .scroll_x()
                .scroll_x_wheel(s.x_wheel)
                .child(el().w(1200.0).h(120.0)),
        )
        .child(el().w_full().h(1500.0))
}

#[test]
fn runtime_discrete_wheel_ease_wheel_line_shift_horizontal_and_scroll_x_wheel() {
    // 1. Plain vertical discrete notch triggers WheelEase over multiple frames and preserves ticks.
    let mut rt = Runtime::new(
        DiscreteState::default(),
        discrete_view,
        (300.0, 300.0),
        Env::new(true, 2.0),
    );
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(true);
    rt.frame(0.0);

    let mut tp = TrackpadState::default();
    let mut dp = TrackpadDispatchState::default();
    apply_raw(&mut rt, &mut tp, &mut dp, disc(UI_GESTURE_STATE_BEGAN, 150.0, 220.0, 0.0, -40.0, None), Mods::default());
    apply_raw(&mut rt, &mut tp, &mut dp, disc(UI_GESTURE_STATE_ENDED, 150.0, 220.0, 0.0, -40.0, None), Mods::default());
    assert!(rt.frame(DT), "discrete notch should animate via WheelEase");
    let _ = rt.frame(DT);
    let mid = scroll_offset(&rt, "page").0;
    assert!(mid > 0.0 && mid < 40.0, "expected mid-ease vertical offset, got {mid}");
    settle(&mut rt, 120);
    assert!((scroll_offset(&rt, "page").0 - 40.0).abs() < 0.5);
    assert_eq!(rt.state.wheel_events.len(), 1);
    let ev = rt.state.wheel_events[0];
    assert_eq!(ev.phase, GesturePhase::Moved);
    assert!(!ev.precise && ev.notch && !ev.cancelled);
    assert_eq!(ev.ticks, Some(-1.0));
    assert_eq!(ev.ticks_x, Some(0.0));

    // 2. wheel_line scales a 40 pt UIKit notch while preserving raw ticks, and Shift swaps
    // vertical->horizontal while preserving ticks/ticks_x and recording unrouted_dy.
    rt.set_wheel_glide(false);
    rt.set_wheel_line(Some(80.0));
    let shift = Some(UI_KEY_MODIFIER_SHIFT);
    apply_raw(&mut rt, &mut tp, &mut dp, disc(UI_GESTURE_STATE_BEGAN, 150.0, 60.0, 0.0, -40.0, shift), Mods::default());
    apply_raw(&mut rt, &mut tp, &mut dp, disc(UI_GESTURE_STATE_ENDED, 150.0, 60.0, 0.0, -40.0, shift), Mods::default());
    rt.frame(DT);
    let shifted = rt.state.wheel_events[1];
    assert_eq!((shifted.dx, shifted.dy), (-80.0, 0.0));
    assert_eq!(shifted.unrouted_dy, Some(-80.0));
    assert_eq!(shifted.ticks, Some(-1.0));
    assert_eq!(shifted.ticks_x, Some(0.0));
    assert!(shifted.mods.shift);
    assert!((scroll_offset(&rt, "strip").1 - 80.0).abs() < 0.5);

    // 3. El::scroll_x_wheel(true) scrolls horizontally on a plain unphased discrete vertical notch.
    let mut rt_xw = Runtime::new(
        DiscreteState { x_wheel: true, ..DiscreteState::default() },
        discrete_view,
        (300.0, 300.0),
        Env::new(true, 2.0),
    );
    rt_xw.set_wheel_glide(false);
    rt_xw.frame(0.0);
    let mut tp_xw = TrackpadState::default();
    let mut dp_xw = TrackpadDispatchState::default();
    apply_raw(&mut rt_xw, &mut tp_xw, &mut dp_xw, disc(UI_GESTURE_STATE_BEGAN, 150.0, 60.0, 0.0, -40.0, None), Mods::default());
    apply_raw(&mut rt_xw, &mut tp_xw, &mut dp_xw, disc(UI_GESTURE_STATE_ENDED, 150.0, 60.0, 0.0, -40.0, None), Mods::default());
    rt_xw.frame(DT);
    assert!(
        (scroll_offset(&rt_xw, "strip").1 - 40.0).abs() < 0.5,
        "El::scroll_x_wheel(true) must convert plain discrete vertical notch into horizontal scroll"
    );
}

#[derive(Default)]
struct ZoomMapState {
    zoom: f32,
    wheels: Vec<WheelEvent>,
    magnifies: Vec<MagnifyEvent>,
    rotates: Vec<RotateEvent>,
}

fn zoom_map_view(s: &ZoomMapState, cx: &mut Cx<ZoomMapState>) -> El {
    cx.zoom(s.zoom);
    col()
        .key("canvas")
        .size(200.0, 200.0)
        .on_wheel(|st: &mut ZoomMapState, ev, _| {
            st.wheels.push(ev);
            true
        })
        .on_magnify(|st: &mut ZoomMapState, ev, _| {
            st.magnifies.push(ev);
            true
        })
        .on_rotate(|st: &mut ZoomMapState, ev, _| {
            st.rotates.push(ev);
            true
        })
}

#[test]
fn runtime_zoom_hover_sync_pinch_rotate_and_map_pointer_off_plane() {
    let mut rt = Runtime::new(
        ZoomMapState { zoom: 2.0, ..ZoomMapState::default() },
        zoom_map_view,
        (400.0, 400.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    let mut tp = TrackpadState::default();
    let mut dp = TrackpadDispatchState::default();
    apply_raw(&mut rt, &mut tp, &mut dp, cont(UI_GESTURE_STATE_BEGAN, 160.0, 120.0, 20.0, -40.0), Mods::default());
    apply_raw(&mut rt, &mut tp, &mut dp, pinch(UI_GESTURE_STATE_BEGAN, 160.0, 120.0, 1.5), Mods::default());
    apply_raw(&mut rt, &mut tp, &mut dp, rot(UI_GESTURE_STATE_BEGAN, 160.0, 120.0, FRAC_PI_2), Mods::default());
    rt.frame(DT);

    assert_eq!(rt.pointer(), Some((80.0, 60.0)), "hover must sync at zoomed view point");
    let moved_wheel = rt
        .state
        .wheels
        .iter()
        .find(|e| e.phase == GesturePhase::Moved)
        .expect("expected continuous wheel Moved");
    assert_eq!((moved_wheel.x, moved_wheel.y), (80.0, 60.0));
    assert_eq!((moved_wheel.dx, moved_wheel.dy), (10.0, -20.0));

    let moved_mag = rt
        .state
        .magnifies
        .iter()
        .find(|e| e.phase == GesturePhase::Moved)
        .expect("expected magnify Moved");
    assert_eq!((moved_mag.x, moved_mag.y), (80.0, 60.0));
    assert!((moved_mag.delta - 0.5).abs() < 1e-5);

    let moved_rot = rt
        .state
        .rotates
        .iter()
        .find(|e| e.phase == GesturePhase::Moved)
        .expect("expected rotate Moved");
    assert_eq!((moved_rot.x, moved_rot.y), (80.0, 60.0));
    assert!((moved_rot.degrees + 90.0).abs() < 1e-4, "UIKit +pi/2 CW -> Rune -90 deg");

    // While a pointer button is held down, scrolling must NOT clobber pointer position via hover sync.
    rt.pointer_down(20.0, 20.0);
    apply_raw(&mut rt, &mut tp, &mut dp, cont(UI_GESTURE_STATE_CHANGED, 200.0, 180.0, 20.0, -60.0), Mods::default());
    assert_eq!(rt.pointer(), Some((20.0, 20.0)), "must not sync hover while button is down");
    rt.pointer_up(20.0, 20.0);

    // End initial gestures cleanly before switching to custom map_pointer.
    apply_raw(&mut rt, &mut tp, &mut dp, cont(UI_GESTURE_STATE_ENDED, 160.0, 120.0, 20.0, -60.0), Mods::default());
    apply_raw(&mut rt, &mut tp, &mut dp, pinch(UI_GESTURE_STATE_ENDED, 160.0, 120.0, 1.5), Mods::default());
    apply_raw(&mut rt, &mut tp, &mut dp, rot(UI_GESTURE_STATE_ENDED, 160.0, 120.0, FRAC_PI_2), Mods::default());
    rt.frame(DT);

    // Custom map_pointer remaps on-plane points and drops off-plane None inputs cleanly.
    rt.set_pointer_map(|_, (wx, wy)| (wx < 200.0).then_some((wx * 0.5 + 10.0, wy * 0.5 + 5.0)));
    rt.state.wheels.clear();
    rt.state.magnifies.clear();
    rt.state.rotates.clear();

    let mut tp_off = TrackpadState::default();
    let mut dp_off = TrackpadDispatchState::default();
    apply_raw(&mut rt, &mut tp_off, &mut dp_off, cont(UI_GESTURE_STATE_BEGAN, 260.0, 80.0, 0.0, -30.0), Mods::default());
    apply_raw(&mut rt, &mut tp_off, &mut dp_off, cont(UI_GESTURE_STATE_ENDED, 260.0, 80.0, 0.0, -30.0), Mods::default());
    apply_raw(&mut rt, &mut tp_off, &mut dp_off, disc(UI_GESTURE_STATE_BEGAN, 260.0, 80.0, 0.0, -40.0, None), Mods::default());
    apply_raw(&mut rt, &mut tp_off, &mut dp_off, pinch(UI_GESTURE_STATE_BEGAN, 260.0, 80.0, 1.4), Mods::default());
    apply_raw(&mut rt, &mut tp_off, &mut dp_off, rot(UI_GESTURE_STATE_BEGAN, 260.0, 80.0, FRAC_PI_4), Mods::default());
    rt.frame(DT);
    assert!(rt.state.wheels.is_empty(), "off-plane wheel must be dropped");
    assert!(rt.state.magnifies.is_empty(), "off-plane pinch must be dropped");
    assert!(rt.state.rotates.is_empty(), "off-plane rotate must be dropped");

    // On-plane custom map_pointer routes through the mapped coordinates.
    apply_raw(&mut rt, &mut tp_off, &mut dp_off, disc(UI_GESTURE_STATE_BEGAN, 100.0, 60.0, 0.0, -40.0, None), Mods::default());
    rt.frame(DT);
    assert_eq!(rt.state.wheels.len(), 1);
    assert_eq!((rt.state.wheels[0].x, rt.state.wheels[0].y), (60.0, 35.0));
}
#[test]
fn runtime_off_plane_ended_delivers_terminal_events_for_wheel_pinch_and_rotate() {
    let mut rt = Runtime::new(
        ZoomMapState { zoom: 1.0, ..ZoomMapState::default() },
        zoom_map_view,
        (400.0, 400.0),
        Env::new(true, 2.0),
    );
    rt.set_pointer_map(|_, (wx, wy)| (wx < 200.0).then_some((wx, wy)));
    rt.frame(0.0);

    let mut tp = TrackpadState::default();
    let mut dp = TrackpadDispatchState::default();

    // Begin all three phased gestures on-plane at distinct coordinates so concurrent gestures
    // must preserve independent fallback coordinates when ending off-plane.
    apply_raw(&mut rt, &mut tp, &mut dp, cont(UI_GESTURE_STATE_BEGAN, 40.0, 50.0, 0.0, -10.0), Mods::default());
    apply_raw(&mut rt, &mut tp, &mut dp, pinch(UI_GESTURE_STATE_BEGAN, 80.0, 60.0, 1.2), Mods::default());
    apply_raw(&mut rt, &mut tp, &mut dp, rot(UI_GESTURE_STATE_BEGAN, 120.0, 70.0, FRAC_PI_4), Mods::default());
    rt.frame(DT);

    // Clear hover (as if pointer left the tilted plane) and deliver Ended off-plane (wx = 260 -> None).
    rt.core_mut().observe_pointer_leave();
    assert_eq!(rt.pointer(), None);
    apply_raw(&mut rt, &mut tp, &mut dp, cont(UI_GESTURE_STATE_ENDED, 260.0, 50.0, 0.0, -25.0), Mods::default());
    apply_raw(&mut rt, &mut tp, &mut dp, pinch(UI_GESTURE_STATE_ENDED, 260.0, 60.0, 1.4), Mods::default());
    apply_raw(&mut rt, &mut tp, &mut dp, rot(UI_GESTURE_STATE_ENDED, 260.0, 70.0, FRAC_PI_2), Mods::default());
    rt.frame(DT);

    assert_eq!(rt.pointer(), None, "off-plane fallback Ended must not recreate hover");
    let end_w = rt.state.wheels.last().expect("wheel Ended delivered");
    assert_eq!(end_w.phase, GesturePhase::Ended);
    assert!(!end_w.cancelled);
    assert_eq!((end_w.x, end_w.y), (40.0, 50.0));
    assert_eq!((end_w.dx, end_w.dy), (0.0, 0.0));

    let end_m = rt.state.magnifies.last().expect("pinch Ended delivered");
    assert_eq!(end_m.phase, GesturePhase::Ended);
    assert!(!end_m.cancelled);
    assert_eq!((end_m.x, end_m.y), (80.0, 60.0));
    assert_eq!(end_m.delta, 0.0);

    let end_r = rt.state.rotates.last().expect("rotate Ended delivered");
    assert_eq!(end_r.phase, GesturePhase::Ended);
    assert!(!end_r.cancelled);
    assert_eq!((end_r.x, end_r.y), (120.0, 70.0));
    assert_eq!(end_r.degrees, 0.0);
}

#[derive(Default)]
struct HoverCancelState {
    hovered: bool,
    hover_events: Vec<bool>,
    wheel_ended_cancelled: usize,
    pinch_ended_cancelled: usize,
    rotate_ended_cancelled: usize,
}

fn hover_cancel_view(_s: &HoverCancelState, _cx: &mut Cx<HoverCancelState>) -> El {
    col()
        .key("target")
        .size(200.0, 200.0)
        .on_hover_change(|st: &mut HoverCancelState, h, _| {
            st.hovered = h;
            st.hover_events.push(h);
        })
        .on_wheel(|st: &mut HoverCancelState, ev, _| {
            if ev.phase == GesturePhase::Ended && ev.cancelled {
                st.wheel_ended_cancelled += 1;
            }
            true
        })
        .on_magnify(|st: &mut HoverCancelState, ev, _| {
            if ev.phase == GesturePhase::Ended && ev.cancelled {
                st.pinch_ended_cancelled += 1;
            }
            true
        })
        .on_rotate(|st: &mut HoverCancelState, ev, _| {
            if ev.phase == GesturePhase::Ended && ev.cancelled {
                st.rotate_ended_cancelled += 1;
            }
            true
        })
}

#[test]
fn detach_and_background_cancellation_keep_hover_cleared() {
    for teardown in [Event::Backgrounded, Event::WindowDetached] {
        let mut s = attached_idle_state();
        let mut rt = Runtime::new(
            HoverCancelState::default(),
            hover_cancel_view,
            (200.0, 200.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);
        let mut dp = TrackpadDispatchState::default();

        let replay = |rt: &mut Runtime<HoverCancelState>, dp: &mut TrackpadDispatchState, fx: Vec<Effect>| {
            for eff in fx {
                match eff {
                    Effect::PointerHover { x, y, telemetry } => {
                        let _ = rt.dispatch_window_hover(x, y, telemetry);
                    }
                    Effect::PointerLeave => {
                        let _ = rt.core_mut().observe_pointer_leave();
                    }
                    Effect::Trackpad(out) => {
                        rt.with_scoped_driver(|core, app| {
                            apply_trackpad_output(core, &*app, out, Mods::default(), dp);
                        });
                    }
                    _ => {}
                }
            }
        };

        // Enter hover and start active continuous scroll, pinch, and rotate gestures.
        replay(
            &mut rt,
            &mut dp,
            step_machine(
                &mut s,
                Event::Hover {
                    raw_state: UI_GESTURE_STATE_BEGAN,
                    x: 80.0,
                    y: 80.0,
                    telemetry: RawUiHoverTelemetry::default(),
                },
            ),
        );
        replay(&mut rt, &mut dp, step_machine(&mut s, Event::Trackpad(cont(UI_GESTURE_STATE_BEGAN, 80.0, 80.0, 0.0, -5.0))));
        replay(&mut rt, &mut dp, step_machine(&mut s, Event::Trackpad(pinch(UI_GESTURE_STATE_BEGAN, 80.0, 80.0, 1.1))));
        replay(&mut rt, &mut dp, step_machine(&mut s, Event::Trackpad(rot(UI_GESTURE_STATE_BEGAN, 80.0, 80.0, 0.2))));
        rt.frame(DT);
        assert!(rt.state.hovered);
        assert_eq!(rt.pointer(), Some((80.0, 80.0)));

        // Teardown emits PointerLeave followed by cancelled Trackpad endings; hover must stay cleared.
        replay(&mut rt, &mut dp, step_machine(&mut s, teardown.clone()));
        rt.frame(DT);

        assert_eq!(rt.pointer(), None, "{teardown:?}: cancelled trackpad must not restore pointer");
        assert!(!rt.state.hovered, "{teardown:?}: cancelled trackpad must not re-enter hover");
        assert_eq!(rt.state.hover_events, vec![true, false], "{teardown:?}: no spurious re-hover");
        assert_eq!(rt.state.wheel_ended_cancelled, 1, "{teardown:?}: wheel cancel delivered");
        assert_eq!(rt.state.pinch_ended_cancelled, 1, "{teardown:?}: pinch cancel delivered");
        assert_eq!(rt.state.rotate_ended_cancelled, 1, "{teardown:?}: rotate cancel delivered");
    }
}

#[test]
fn explicit_zero_modifier_flags_override_stale_fallback_mods() {
    let mut rt = Runtime::new(
        DiscreteState::default(),
        discrete_view,
        (300.0, 300.0),
        Env::new(true, 2.0),
    );
    rt.set_wheel_glide(false);
    rt.frame(0.0);

    let mut tp = TrackpadState::default();
    let mut dp = TrackpadDispatchState::default();
    let stale_shift = Mods { shift: true, ..Mods::default() };

    // Explicit Some(0) from UIKit modifierFlags overrides stale fallback_mods (Shift released).
    apply_raw(&mut rt, &mut tp, &mut dp, disc(UI_GESTURE_STATE_BEGAN, 150.0, 60.0, 0.0, -40.0, Some(0)), stale_shift);
    apply_raw(&mut rt, &mut tp, &mut dp, disc(UI_GESTURE_STATE_ENDED, 150.0, 60.0, 0.0, -40.0, Some(0)), stale_shift);
    rt.frame(DT);
    let ev0 = rt.state.wheel_events[0];
    assert!(!ev0.mods.shift, "explicit Some(0) must override stale fallback shift");
    assert_eq!((ev0.dx, ev0.dy), (0.0, -40.0));
    assert_eq!(ev0.unrouted_dy, None);

    // Same for continuous scroll with explicit Some(0).
    apply_raw(
        &mut rt,
        &mut tp,
        &mut dp,
        RawTrackpadEvent::ContinuousScroll {
            raw_state: UI_GESTURE_STATE_BEGAN,
            x: 150.0,
            y: 60.0,
            translation_x: 0.0,
            translation_y: -12.0,
            modifier_flags: Some(0),
        },
        stale_shift,
    );
    apply_raw(
        &mut rt,
        &mut tp,
        &mut dp,
        RawTrackpadEvent::ContinuousScroll {
            raw_state: UI_GESTURE_STATE_ENDED,
            x: 150.0,
            y: 60.0,
            translation_x: 0.0,
            translation_y: -12.0,
            modifier_flags: Some(0),
        },
        stale_shift,
    );
    rt.frame(DT);
    assert!(
        rt.state.wheel_events[1..].iter().all(|e| !e.mods.shift),
        "continuous scroll with explicit Some(0) must ignore stale fallback shift"
    );

    // When UIKit modifierFlags is unavailable (None), fallback_mods is used.
    let before = rt.state.wheel_events.len();
    apply_raw(&mut rt, &mut tp, &mut dp, disc(UI_GESTURE_STATE_BEGAN, 150.0, 60.0, 0.0, -40.0, None), stale_shift);
    apply_raw(&mut rt, &mut tp, &mut dp, disc(UI_GESTURE_STATE_ENDED, 150.0, 60.0, 0.0, -40.0, None), stale_shift);
    rt.frame(DT);
    let ev_fb = rt.state.wheel_events[before];
    assert!(ev_fb.mods.shift, "None modifier_flags must fall back to fallback_mods");
    assert_eq!((ev_fb.dx, ev_fb.dy), (-40.0, 0.0));
    assert_eq!(ev_fb.unrouted_dy, Some(-40.0));
}