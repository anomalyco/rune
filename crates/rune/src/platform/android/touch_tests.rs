//! Host-side unit tests for Android `MotionEvent` action mapping, coordinate/time conversion,
//! and end-to-end touch tap/scroll/fling/long-press/cancel behavior on a Rune `Runtime`.

use super::touch::{
    ACTION_CANCEL, ACTION_DOWN, ACTION_HOVER_ENTER, ACTION_HOVER_EXIT, ACTION_HOVER_MOVE,
    ACTION_MOVE, ACTION_OUTSIDE, ACTION_POINTER_DOWN, ACTION_POINTER_UP, ACTION_SCROLL, ACTION_UP,
    FLAG_CANCELED, action_to_phase, event_time_ms_to_secs, long_press_ms_to_secs,
    pointer_id_to_u64, px_to_dp_point,
};
use crate::{Cx, El, Env, Runtime, ScrollSpec, TouchPhase, col, el};

#[test]
fn action_to_phase_maps_every_android_touch_action_and_flag_canceled() {
    assert_eq!(action_to_phase(ACTION_DOWN, 0), Some(TouchPhase::Started));
    assert_eq!(action_to_phase(ACTION_POINTER_DOWN, 0), Some(TouchPhase::Started));
    // Unmasked action with pointer index 2 encoded in bits 8..15 still maps cleanly.
    assert_eq!(action_to_phase(ACTION_POINTER_DOWN | (2 << 8), 0), Some(TouchPhase::Started));

    assert_eq!(action_to_phase(ACTION_MOVE, 0), Some(TouchPhase::Moved));

    assert_eq!(action_to_phase(ACTION_UP, 0), Some(TouchPhase::Ended));
    assert_eq!(action_to_phase(ACTION_POINTER_UP, 0), Some(TouchPhase::Ended));
    assert_eq!(action_to_phase(ACTION_POINTER_UP | (1 << 8), 0), Some(TouchPhase::Ended));

    // API 33+ FLAG_CANCELED turns UP / POINTER_UP into Cancelled (never a tap).
    assert_eq!(action_to_phase(ACTION_UP, FLAG_CANCELED), Some(TouchPhase::Cancelled));
    assert_eq!(action_to_phase(ACTION_POINTER_UP | (1 << 8), FLAG_CANCELED), Some(TouchPhase::Cancelled));
    assert_eq!(action_to_phase(ACTION_CANCEL, 0), Some(TouchPhase::Cancelled));

    // Non-touch actions are ignored.
    for ignored in [
        ACTION_OUTSIDE,
        ACTION_HOVER_MOVE,
        ACTION_SCROLL,
        ACTION_HOVER_ENTER,
        ACTION_HOVER_EXIT,
        99,
        -1,
    ] {
        assert_eq!(action_to_phase(ignored, 0), None, "action {ignored} must not map to TouchPhase");
    }
}

#[test]
fn coordinate_timestamp_pointer_id_and_long_press_conversions() {
    assert_eq!(px_to_dp_point(300.0, 600.0, 3.0), Some((100.0, 200.0)));
    assert_eq!(px_to_dp_point(50.0, 80.0, 0.0), Some((50.0, 80.0)));
    assert_eq!(px_to_dp_point(50.0, 80.0, f32::NAN), Some((50.0, 80.0)));
    assert_eq!(px_to_dp_point(f32::NAN, 80.0, 2.0), None);
    assert_eq!(px_to_dp_point(50.0, f32::INFINITY, 2.0), None);

    assert_eq!(pointer_id_to_u64(0), 0);
    assert_eq!(pointer_id_to_u64(7), 7);
    assert_ne!(pointer_id_to_u64(-1), pointer_id_to_u64(0));

    assert!((event_time_ms_to_secs(12_345) - 12.345).abs() < 1e-9);

    assert_eq!(long_press_ms_to_secs(400), Some(0.4));
    assert_eq!(long_press_ms_to_secs(1000), Some(1.0));
    assert_eq!(long_press_ms_to_secs(1500), Some(1.5));
    assert_eq!(long_press_ms_to_secs(0), None);
    assert_eq!(long_press_ms_to_secs(-400), None);
}

#[test]
fn android_touch_pipeline_drives_tap_batched_fling_and_400ms_long_press() {
    #[derive(Default)]
    struct S {
        taps: usize,
        holds: usize,
        touch_controls: bool,
        hover_none: bool,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let _ = (s.touch_controls, s.hover_none);
        let tc = cx.touch_controls();
        let hn = cx.hover_none();
        col().size(360.0, 640.0)
            .child(
                el().key("btn")
                    .size(360.0, 60.0)
                    .on_press(move |s: &mut S| {
                        s.taps += 1;
                        s.touch_controls = tc;
                        s.hover_none = hn;
                    })
                    .on_secondary_press(|s: &mut S, _, _| s.holds += 1),
            )
            .child(
                col().key("list")
                    .w_full()
                    .h(400.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..40).map(|i| el().key(format!("r{i}")).w_full().h(48.0))),
            )
    }

    let scale = 3.0f32;
    let mut rt = Runtime::new(S::default(), view, (360.0, 640.0), Env::new(true, scale));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.set_touch_controls(true);
    rt.set_touch_long_press(long_press_ms_to_secs(400).unwrap());
    rt.frame(0.0);

    let feed = |rt: &mut Runtime<S>, action: i32, flags: i32, id: i32, x_px: f32, y_px: f32, t_ms: i64| {
        if let (Some(phase), Some((x, y))) = (action_to_phase(action, flags), px_to_dp_point(x_px, y_px, scale)) {
            rt.touch(pointer_id_to_u64(id), phase, x, y, event_time_ms_to_secs(t_ms));
        }
    };

    // 1. Tap on button reports Cx::touch_controls() == true and Cx::hover_none() == true.
    feed(&mut rt, ACTION_DOWN, 0, 0, 180.0 * scale, 30.0 * scale, 1_000);
    feed(&mut rt, ACTION_UP, 0, 0, 180.0 * scale, 30.0 * scale, 1_040);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, 1);
    assert!(rt.state.touch_controls && rt.state.hover_none);

    // 2. FLAG_CANCELED on ACTION_UP cancels without firing a tap.
    feed(&mut rt, ACTION_DOWN, 0, 0, 180.0 * scale, 30.0 * scale, 1_100);
    feed(&mut rt, ACTION_UP, FLAG_CANCELED, 0, 180.0 * scale, 30.0 * scale, 1_130);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, 1, "FLAG_CANCELED must not commit a tap");

    // 3. Long-press arms and fires at Android's 400 ms delay.
    let t0 = rt.core().clock;
    feed(&mut rt, ACTION_DOWN, 0, 0, 180.0 * scale, 30.0 * scale, 1_200);
    assert!((rt.wake_deadline().unwrap() - (t0 + 0.4)).abs() < 1e-9);
    rt.frame.test_clock_mut().unwrap().seek(t0 + 0.41);
    rt.frame(0.41);
    assert_eq!(rt.state.holds, 1, "long-press fires at 400 ms");
    feed(&mut rt, ACTION_UP, 0, 0, 180.0 * scale, 30.0 * scale, 1_650);
    rt.frame(0.0);
    assert_eq!(rt.state.taps, 1, "lifting after long-press must not also tap");

    // 4. Batched ACTION_MOVE historical samples scroll under the finger and fling after lift.
    let list_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("list")).unwrap().id;
    feed(&mut rt, ACTION_DOWN, 0, 0, 180.0 * scale, 300.0 * scale, 2_000);
    for i in 1..=5 {
        let y = (300.0 - 24.0 * i as f32) * scale;
        feed(&mut rt, ACTION_MOVE, 0, 0, 180.0 * scale, y, 2_000 + i * 8);
    }
    feed(&mut rt, ACTION_UP, 0, 0, 180.0 * scale, 180.0 * scale, 2_044);
    rt.frame(1.0 / 60.0);
    let lifted = rt.core().semantic_view().scroll_state(list_id).unwrap().offset;
    assert!(lifted >= 100.0, "list followed finger during batched move: {lifted}");
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        rt.core().semantic_view().scroll_state(list_id).unwrap().offset > lifted + 40.0,
        "list coasted on momentum after lift: {} vs {lifted}",
        rt.core().semantic_view().scroll_state(list_id).unwrap().offset
    );
}

#[test]
fn android_stylus_telemetry_hover_and_eraser_mapping() {
    use std::f32::consts::{FRAC_PI_2, FRAC_PI_6};
    use super::touch::{
        BUTTON_STYLUS_PRIMARY, HoverAction, RawAndroidTouchTelemetry, TOOL_TYPE_ERASER,
        TOOL_TYPE_FINGER, TOOL_TYPE_MOUSE, TOOL_TYPE_STYLUS, TOOL_TYPE_UNKNOWN, action_to_hover,
        raw_telemetry_to_pointer, tool_type_to_kind,
    };
    use crate::PointerKind;

    assert_eq!(tool_type_to_kind(TOOL_TYPE_UNKNOWN), (PointerKind::Touch, false));
    assert_eq!(tool_type_to_kind(TOOL_TYPE_FINGER), (PointerKind::Touch, false));
    assert_eq!(tool_type_to_kind(TOOL_TYPE_STYLUS), (PointerKind::Pen, false));
    assert_eq!(tool_type_to_kind(TOOL_TYPE_ERASER), (PointerKind::Pen, true));
    assert_eq!(tool_type_to_kind(TOOL_TYPE_MOUSE), (PointerKind::Mouse, false));

    assert_eq!(action_to_hover(ACTION_HOVER_ENTER), Some(HoverAction::Move));
    assert_eq!(action_to_hover(ACTION_HOVER_MOVE), Some(HoverAction::Move));
    assert_eq!(action_to_hover(ACTION_HOVER_EXIT), Some(HoverAction::Exit));
    assert_eq!(action_to_hover(ACTION_MOVE), None);

    let stylus = raw_telemetry_to_pointer(
        5,
        RawAndroidTouchTelemetry {
            tool_type: TOOL_TYPE_STYLUS,
            button_state: BUTTON_STYLUS_PRIMARY,
            pressure: 0.65,
            tilt_rad: FRAC_PI_6,
            orientation_rad: FRAC_PI_2,
            touch_major_px: 12.0,
            touch_minor_px: 6.0,
        },
        2.0,
    );
    assert_eq!(stylus.kind, PointerKind::Pen);
    assert_eq!(stylus.id, 5);
    let sm = stylus.metrics.expect("stylus metrics");
    assert!((sm.pressure.unwrap() - 0.65).abs() < 1e-6);
    assert!((sm.tilt_x - 30.0).abs() < 1e-2);
    assert!(sm.tilt_y.abs() < 1e-2);
    assert!(sm.barrel && !sm.eraser);
    // At orientation = +π/2 (horizontal), major=6dp lies along X and minor=3dp along Y.
    let [cw, ch] = sm.contact_size.expect("contact size");
    assert!((cw - 6.0).abs() < 1e-3 && (ch - 3.0).abs() < 1e-3, "got ({cw}, {ch})");

    let eraser = raw_telemetry_to_pointer(
        6,
        RawAndroidTouchTelemetry { tool_type: TOOL_TYPE_ERASER, pressure: 0.3, ..Default::default() },
        1.0,
    );
    assert_eq!(eraser.kind, PointerKind::Pen);
    assert!(eraser.metrics.unwrap().eraser);

    let mouse = raw_telemetry_to_pointer(
        7,
        RawAndroidTouchTelemetry { tool_type: TOOL_TYPE_MOUSE, pressure: 1.0, ..Default::default() },
        1.0,
    );
    assert_eq!(mouse.kind, PointerKind::Mouse);
    assert_eq!(mouse.metrics, None);

    // Android state machine forwards stylus hover enter/move/exit as PointerHover / PointerLeave.
    let mut s = super::machine::State::default();
    let _ = super::machine::step(&mut s, super::machine::Event::Resumed);
    let _ = super::machine::step(
        &mut s,
        super::machine::Event::SurfaceCreated { width_px: 600, height_px: 800, scale: 2.0, dark: false },
    );
    let hover_fx: Vec<_> = super::machine::step(
        &mut s,
        super::machine::Event::Touch(super::touch::RawAndroidTouch {
            action: ACTION_HOVER_MOVE,
            flags: 0,
            pointer_id: 5,
            x_px: 200.0,
            y_px: 100.0,
            time_ms: 500, time_ns: -1,
            telemetry: RawAndroidTouchTelemetry {
                tool_type: TOOL_TYPE_STYLUS,
                pressure: 0.0,
                tilt_rad: FRAC_PI_6,
                orientation_rad: 0.0,
                ..Default::default()
            },
        }),
    )
    .into_iter()
    .collect();
    assert!(hover_fx.iter().any(|e| matches!(
        e,
        super::machine::Effect::PointerHover { x, y, telemetry }
            if (*x - 100.0).abs() < 1e-3 && (*y - 50.0).abs() < 1e-3 && telemetry.kind == PointerKind::Pen
    )));
    let exit_fx: Vec<_> = super::machine::step(
        &mut s,
        super::machine::Event::Touch(super::touch::RawAndroidTouch {
            action: ACTION_HOVER_EXIT,
            flags: 0,
            pointer_id: 5,
            x_px: 200.0,
            y_px: 100.0,
            time_ms: 510, time_ns: -1,
            telemetry: RawAndroidTouchTelemetry { tool_type: TOOL_TYPE_STYLUS, ..Default::default() },
        }),
    )
    .into_iter()
    .collect();
    assert!(exit_fx.iter().any(|e| matches!(e, super::machine::Effect::PointerLeave)));
}

#[test]
fn android_scroll_sign_scaling_modifiers_and_notch_decoding() {
    use super::input::{META_ALT_MASK, META_CTRL_MASK, META_META_MASK, META_SHIFT_MASK};
    use super::touch::{DEFAULT_SCROLL_FACTOR_DP, RawAndroidScroll, decode_android_scroll};

    let scale = 3.0f32;
    let base = RawAndroidScroll {
        x_px: 300.0, y_px: 600.0, h_scroll: 0.0, v_scroll: -1.0,
        h_factor_px: 144.0, v_factor_px: 192.0, meta_state: 0,
    };

    // Wheel down (AXIS_VSCROLL = -1.0) -> dy = -64 dp (moves content up / increases scrollY).
    let down = decode_android_scroll(base, scale).expect("down wheel");
    assert_eq!((down.x, down.y, down.dx, down.dy), (100.0, 200.0, 0.0, -64.0));
    assert_eq!((down.raw_h_ticks, down.raw_v_ticks, down.unrouted_dy, down.notch), (0.0, -1.0, None, true));

    // Wheel up (AXIS_VSCROLL = +1.0) -> dy = +64 dp (moves content down / decreases scrollY).
    let up = decode_android_scroll(RawAndroidScroll { v_scroll: 1.0, ..base }, scale).expect("up wheel");
    assert_eq!((up.dx, up.dy, up.raw_v_ticks, up.notch), (0.0, 64.0, 1.0, true));

    // Horizontal scroll right (AXIS_HSCROLL = +1.0) -> dx = -48 dp; left (-1.0) -> dx = +48 dp.
    let right = decode_android_scroll(RawAndroidScroll { h_scroll: 1.0, v_scroll: 0.0, ..base }, scale).expect("right");
    assert_eq!((right.dx, right.dy, right.raw_h_ticks, right.notch), (-48.0, 0.0, -1.0, true));
    let left = decode_android_scroll(RawAndroidScroll { h_scroll: -1.0, v_scroll: 0.0, ..base }, scale).expect("left");
    assert_eq!((left.dx, left.dy, left.raw_h_ticks), (48.0, 0.0, 1.0));

    // Non-positive ViewConfiguration scroll factors fall back to DEFAULT_SCROLL_FACTOR_DP.
    let fallback = decode_android_scroll(RawAndroidScroll { h_factor_px: 0.0, v_factor_px: -10.0, ..base }, scale).unwrap();
    assert_eq!(fallback.dy, -DEFAULT_SCROLL_FACTOR_DP);

    // Fractional two-finger touchpad scroll clears `notch`.
    let pad = decode_android_scroll(RawAndroidScroll { h_scroll: 0.5, v_scroll: -0.25, ..base }, scale).unwrap();
    assert_eq!((pad.dx, pad.dy, pad.notch), (-24.0, -16.0, false));

    // Shift + vertical wheel swaps axes to horizontal while preserving raw_v_ticks and unrouted_dy.
    let shifted = decode_android_scroll(RawAndroidScroll { meta_state: META_SHIFT_MASK, ..base }, scale).unwrap();
    assert_eq!((shifted.dx, shifted.dy, shifted.unrouted_dy, shifted.raw_v_ticks), (-64.0, 0.0, Some(-64.0), -1.0));
    assert!(shifted.mods.shift && !shifted.mods.ctrl);

    // Shift + already-horizontal scroll does not double-swap.
    let shift_h = decode_android_scroll(
        RawAndroidScroll { h_scroll: 1.0, v_scroll: -1.0, meta_state: META_SHIFT_MASK, ..base },
        scale,
    ).unwrap();
    assert_eq!((shift_h.dx, shift_h.dy, shift_h.unrouted_dy), (-48.0, -64.0, None));

    // Ctrl + Shift + wheel keeps vertical axis and forwards all modifiers.
    let all_mods = decode_android_scroll(
        RawAndroidScroll { meta_state: META_SHIFT_MASK | META_CTRL_MASK | META_ALT_MASK | META_META_MASK, ..base },
        scale,
    ).unwrap();
    assert_eq!((all_mods.dx, all_mods.dy, all_mods.unrouted_dy), (0.0, -64.0, None));
    assert!(all_mods.mods.shift && all_mods.mods.ctrl && all_mods.mods.cmd && all_mods.mods.alt && all_mods.mods.logo);

    // Zero or non-finite deltas/coordinates are dropped cleanly.
    assert_eq!(decode_android_scroll(RawAndroidScroll { h_scroll: 0.0, v_scroll: 0.0, ..base }, scale), None);
    assert_eq!(decode_android_scroll(RawAndroidScroll { v_scroll: f32::NAN, ..base }, scale), None);
    assert_eq!(decode_android_scroll(RawAndroidScroll { h_scroll: f32::INFINITY, ..base }, scale), None);
    assert_eq!(decode_android_scroll(RawAndroidScroll { x_px: f32::NAN, ..base }, scale), None);
}

#[test]
fn android_wheel_scrolls_vertical_horizontal_custom_handler_wheel_line_and_ctrl_pinch() {
    use super::input::{META_CTRL_MASK, META_SHIFT_MASK};
    use super::touch::{RawAndroidScroll, apply_android_wheel, decode_android_scroll};
    use crate::{MagnifyEvent, WheelEvent, row};

    #[derive(Default)]
    struct S { wheels: Vec<WheelEvent>, magnifies: Vec<MagnifyEvent> }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(360.0, 640.0)
            .child(
                col().key("vlist").w_full().h(200.0).scroll(ScrollSpec { stick_bottom: false })
                    .children((0..30).map(|i| el().key(format!("v{i}")).w_full().h(40.0))),
            )
            .child(
                row().key("hlist").w_full().h(120.0).scroll_x()
                    .children((0..20).map(|i| el().key(format!("h{i}")).size(80.0, 120.0))),
            )
            .child(
                el().key("canvas").w_full().h(200.0).hit()
                    .on_wheel(|s: &mut S, ev, _| { s.wheels.push(ev); true })
                    .on_magnify(|s: &mut S, ev, _| { s.magnifies.push(ev); true }),
            )
    }

    let scale = 2.0f32;
    let mut rt = Runtime::new(S::default(), view, (360.0, 640.0), Env::new(true, scale));
    rt.set_wheel_glide(false);
    rt.frame(0.0);

    let send = |rt: &mut Runtime<S>, x: f32, y: f32, h: f32, v: f32, hf: f32, vf: f32, meta: i32| {
        let raw = RawAndroidScroll {
            x_px: x * scale, y_px: y * scale, h_scroll: h, v_scroll: v,
            h_factor_px: hf * scale, v_factor_px: vf * scale, meta_state: meta,
        };
        let wheel = decode_android_scroll(raw, scale).expect("valid scroll");
        let (core, app) = rt.split_mut();
        apply_android_wheel(core, &app, wheel);
    };

    // 1. Vertical wheel down increases vlist scroll_y by platform step (64 dp); up decreases it.
    send(&mut rt, 100.0, 100.0, 0.0, -1.0, 64.0, 64.0, 0);
    rt.frame(1.0 / 60.0);
    let (_, vy_down) = rt.scroll_offset_f64("vlist").expect("vlist offset");
    assert!((vy_down - 64.0).abs() < 1e-2, "expected vlist y ~ 64.0, got {vy_down}");

    send(&mut rt, 100.0, 100.0, 0.0, 0.5, 64.0, 64.0, 0);
    rt.frame(1.0 / 60.0);
    let (_, vy_up) = rt.scroll_offset_f64("vlist").expect("vlist offset after up");
    assert!((vy_up - 32.0).abs() < 1e-2, "expected vlist y ~ 32.0, got {vy_up}");

    // 2. Horizontal AXIS_HSCROLL (+1.0) and Shift+VSCROLL (-1.0) both scroll hlist right (+offset_x).
    send(&mut rt, 100.0, 260.0, 1.0, 0.0, 48.0, 64.0, 0);
    rt.frame(1.0 / 60.0);
    let (hx1, _) = rt.scroll_offset_f64("hlist").expect("hlist offset");
    assert!((hx1 - 48.0).abs() < 1e-2, "expected hlist x ~ 48.0, got {hx1}");

    send(&mut rt, 100.0, 260.0, 0.0, -1.0, 48.0, 64.0, META_SHIFT_MASK);
    rt.frame(1.0 / 60.0);
    let (hx2, _) = rt.scroll_offset_f64("hlist").expect("hlist offset after shift wheel");
    assert!((hx2 - 112.0).abs() < 1e-2, "expected hlist x ~ 112.0, got {hx2}");

    // 3. Explicit wheel_line override applies to on_wheel handlers; Ctrl+wheel triggers on_magnify.
    rt.frame(0.6);
    rt.set_wheel_line(Some(50.0));
    send(&mut rt, 100.0, 400.0, 0.0, -1.0, 64.0, 64.0, 0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.wheels.len(), 1);
    assert_eq!(
        (rt.state.wheels[0].dx, rt.state.wheels[0].dy, rt.state.wheels[0].ticks, rt.state.wheels[0].ticks_x, rt.state.wheels[0].notch),
        (0.0, -50.0, Some(-1.0), Some(0.0), true),
    );

    // Native horizontal AXIS_HSCROLL (+1.0 -> -1.0 ticks_x) stays distinct from Shift+vertical.
    send(&mut rt, 100.0, 400.0, 1.0, 0.0, 48.0, 64.0, 0);
    send(&mut rt, 100.0, 400.0, 0.0, -1.0, 48.0, 64.0, META_SHIFT_MASK);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.wheels.len(), 3);
    assert_eq!(
        (rt.state.wheels[1].dx, rt.state.wheels[1].dy, rt.state.wheels[1].ticks, rt.state.wheels[1].ticks_x, rt.state.wheels[1].unrouted_dy),
        (-50.0, 0.0, Some(0.0), Some(-1.0), None),
    );
    assert_eq!(
        (rt.state.wheels[2].dx, rt.state.wheels[2].dy, rt.state.wheels[2].ticks, rt.state.wheels[2].ticks_x, rt.state.wheels[2].unrouted_dy),
        (-50.0, 0.0, Some(-1.0), Some(0.0), Some(-50.0)),
    );

    send(&mut rt, 100.0, 400.0, 0.0, 1.0, 64.0, 64.0, META_CTRL_MASK);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.magnifies.len(), 1, "Ctrl+wheel must reach on_magnify");
    assert!(rt.state.magnifies[0].wheel && rt.state.magnifies[0].ticks == Some(1.0));
    assert!((rt.state.magnifies[0].delta - 0.2).abs() < 1e-5);
    assert_eq!(rt.state.wheels.len(), 3, "consumed Ctrl+wheel pinch must not also deliver on_wheel");
}

fn drive_android_stack(
    m: &mut super::machine::State,
    st: &mut super::stack::PageStack,
    ev: super::machine::Event,
) -> Vec<super::machine::Effect> {
    use super::machine::Effect;
    let fx: Vec<_> = super::machine::step(m, ev).into_iter().collect();
    for effect in &fx {
        match effect {
            Effect::AttachSurface { viewport, scale } => st.set_viewport(*viewport, *scale),
            Effect::SetActive(active) => st.set_host_focused(*active),
            Effect::Touch(touch) => st.touch_decoded(*touch),
            Effect::PointerHover { x, y, telemetry } => st.pointer_hover(*x, *y, *telemetry),
            Effect::PointerMove { x, y, telemetry } => st.pointer_move(*x, *y, *telemetry),
            Effect::PointerButton { x, y, button, pressed, telemetry } => {
                st.mouse_button(*x, *y, *button, *pressed, *telemetry);
            }
            Effect::PointerCancel => st.cancel_pointer(),
            Effect::PointerLeave => st.pointer_leave(),
            Effect::Wheel(wheel) => st.wheel(*wheel),
            _ => {}
        }
    }
    fx
}

fn mouse_touch_ev(scale: f32, action: i32, btn: i32, x_dp: f32, y_dp: f32, t: i64) -> super::machine::Event {
    super::machine::Event::Touch(super::touch::RawAndroidTouch {
        action, flags: 0, pointer_id: 0, x_px: x_dp * scale, y_px: y_dp * scale, time_ms: t, time_ns: -1,
        telemetry: super::touch::RawAndroidTouchTelemetry {
            tool_type: super::touch::TOOL_TYPE_MOUSE,
            button_state: btn,
            ..Default::default()
        },
    })
}

#[test]
fn android_mouse_buttons_dedup_right_click_middle_click_drag_and_hover_cursor() {
    use std::sync::{Arc, Mutex};
    use super::machine::{Event, State};
    use super::stack::PageStack;
    use super::touch::{
        BUTTON_BACK, BUTTON_FORWARD, BUTTON_PRIMARY, BUTTON_SECONDARY, BUTTON_STYLUS_PRIMARY,
        BUTTON_TERTIARY, POINTER_ICON_ARROW, POINTER_ICON_GRAB, POINTER_ICON_GRABBING,
        POINTER_ICON_HAND, POINTER_ICON_NULL, POINTER_ICON_TEXT, RawAndroidMouseButton,
        android_button_to_pointer, cursor_to_android_pointer_icon,
    };
    use crate::el::Cursor;
    use crate::{App, AppSpec, PointerButton, WindowSpec};

    assert_eq!(android_button_to_pointer(BUTTON_PRIMARY), Some(PointerButton::Primary));
    assert_eq!(android_button_to_pointer(BUTTON_SECONDARY), Some(PointerButton::Secondary));
    assert_eq!(android_button_to_pointer(BUTTON_TERTIARY), Some(PointerButton::Middle));
    assert_eq!(android_button_to_pointer(BUTTON_BACK), Some(PointerButton::Back));
    assert_eq!(android_button_to_pointer(BUTTON_FORWARD), Some(PointerButton::Forward));
    assert_eq!(android_button_to_pointer(BUTTON_STYLUS_PRIMARY), None);
    assert_eq!(android_button_to_pointer(0), None);

    assert_eq!(cursor_to_android_pointer_icon(Cursor::Default), POINTER_ICON_ARROW);
    assert_eq!(cursor_to_android_pointer_icon(Cursor::Pointer), POINTER_ICON_HAND);
    assert_eq!(cursor_to_android_pointer_icon(Cursor::Text), POINTER_ICON_TEXT);
    assert_eq!(cursor_to_android_pointer_icon(Cursor::Grab), POINTER_ICON_GRAB);
    assert_eq!(cursor_to_android_pointer_icon(Cursor::Grabbing), POINTER_ICON_GRABBING);
    assert_eq!(cursor_to_android_pointer_icon(Cursor::Hidden), POINTER_ICON_NULL);

    #[derive(Default)]
    struct Counts { primary: usize, secondary: usize, middle: usize, hover_events: Vec<bool> }
    #[derive(Default)]
    struct AppS { counts: Arc<Mutex<Counts>> }

    let counts = Arc::new(Mutex::new(Counts::default()));
    let c_init = Arc::clone(&counts);
    let app = App::new(AppSpec::new("Mouse", (360.0, 640.0), AppS::default, |_, _| {
        col().size(360.0, 640.0)
            .child(
                el().key("target").size(360.0, 100.0).hit().cursor(Cursor::Pointer)
                    .on_hover_change(|s: &mut AppS, hovered, _| s.counts.lock().unwrap().hover_events.push(hovered))
                    .on_press(|s: &mut AppS| s.counts.lock().unwrap().primary += 1)
                    .on_secondary_press(|s: &mut AppS, _, _| s.counts.lock().unwrap().secondary += 1)
                    .on_middle_press(|s: &mut AppS| s.counts.lock().unwrap().middle += 1),
            )
            .child(
                col().key("list").w_full().h(400.0).scroll(ScrollSpec { stick_bottom: false })
                    .children((0..30).map(|i| el().key(format!("r{i}")).w_full().h(48.0))),
            )
    }))
    .init(move || AppS { counts: c_init });

    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);

    let mut machine = State::default();
    let drive = drive_android_stack;
    let scale = 2.0f32;
    let mouse_ev = |action, btn, x, y, t| mouse_touch_ev(scale, action, btn, x, y, t);
    let btn_ev = |pressed: bool, bit: i32, x: f32, y: f32| Event::MouseButton(RawAndroidMouseButton {
        pressed, pointer_id: 0, button_bit: bit, x_px: x * scale, y_px: y * scale,
    });

    drive(&mut machine, &mut stack, Event::Started);
    drive(&mut machine, &mut stack, Event::Resumed);
    drive(&mut machine, &mut stack, Event::SurfaceCreated { width_px: 720, height_px: 1280, scale, dark: true });
    stack.step_top_frame(0.0);

    // 1. Mouse hover enter/move/exit updates hover state and cursor icon.
    drive(&mut machine, &mut stack, mouse_ev(ACTION_HOVER_ENTER, 0, 100.0, 40.0, 10));
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(stack.top_cursor(), Cursor::Pointer);
    assert_eq!(counts.lock().unwrap().hover_events, [true]);

    drive(&mut machine, &mut stack, mouse_ev(ACTION_HOVER_EXIT, 0, 100.0, 40.0, 20));
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(stack.top_cursor(), Cursor::Default);
    assert_eq!(counts.lock().unwrap().hover_events, [true, false]);

    // 2. Full Android right-click sequence (ACTION_DOWN + ACTION_BUTTON_PRESS + RELEASE + ACTION_UP)
    // fires on_secondary_press exactly once without triggering primary on_press.
    drive(&mut machine, &mut stack, mouse_ev(ACTION_DOWN, BUTTON_SECONDARY, 100.0, 40.0, 30));
    drive(&mut machine, &mut stack, btn_ev(true, BUTTON_SECONDARY, 100.0, 40.0));
    drive(&mut machine, &mut stack, btn_ev(false, BUTTON_SECONDARY, 100.0, 40.0));
    drive(&mut machine, &mut stack, mouse_ev(ACTION_UP, 0, 100.0, 40.0, 50));
    stack.step_top_frame(1.0 / 60.0);
    {
        let c = counts.lock().unwrap();
        assert_eq!((c.secondary, c.primary), (1, 0), "right click must fire secondary once and never primary");
    }

    // 3. Middle click via ACTION_BUTTON_PRESS / RELEASE fires on_middle_press once.
    drive(&mut machine, &mut stack, btn_ev(true, BUTTON_TERTIARY, 100.0, 40.0));
    drive(&mut machine, &mut stack, btn_ev(false, BUTTON_TERTIARY, 100.0, 40.0));
    stack.step_top_frame(1.0 / 60.0);
    {
        let c = counts.lock().unwrap();
        assert_eq!((c.middle, c.primary), (1, 0), "middle click must fire middle once and never primary");
    }

    // 4. Mouse press-and-drag over a scroll list must NOT start touch-scroll panning.
    drive(&mut machine, &mut stack, mouse_ev(ACTION_DOWN, BUTTON_PRIMARY, 180.0, 300.0, 100));
    for i in 1..=5 {
        drive(&mut machine, &mut stack, mouse_ev(ACTION_MOVE, BUTTON_PRIMARY, 180.0, 300.0 - 20.0 * i as f32, 100 + i * 10));
    }
    drive(&mut machine, &mut stack, mouse_ev(ACTION_CANCEL, 0, 180.0, 200.0, 160));
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(machine.mouse_buttons, 0, "ACTION_CANCEL must clear tracked mouse buttons");
    let (_, list_y) = stack.top_runtime_core().unwrap().scroll_offset_f64("list").unwrap();
    assert!(list_y.abs() < 1e-3, "mouse drag must not touch-scroll list, got y={list_y}");
}

#[test]
fn android_scroll_mouse_button_and_hover_reject_detached_destroyed_and_unattached() {
    use super::machine::{Effect, Event, State, step};
    use super::touch::{
        BUTTON_SECONDARY, RawAndroidMouseButton, RawAndroidScroll, RawAndroidTouchTelemetry,
        TOOL_TYPE_MOUSE,
    };

    let scroll = Event::Scroll(RawAndroidScroll {
        x_px: 100.0, y_px: 100.0, h_scroll: 0.0, v_scroll: -1.0,
        h_factor_px: 64.0, v_factor_px: 64.0, meta_state: 0,
    });
    let btn_down = Event::MouseButton(RawAndroidMouseButton {
        pressed: true, pointer_id: 0, button_bit: BUTTON_SECONDARY, x_px: 100.0, y_px: 100.0,
    });
    let hover = Event::Touch(super::touch::RawAndroidTouch {
        action: ACTION_HOVER_MOVE, flags: 0, pointer_id: 0, x_px: 100.0, y_px: 100.0, time_ms: 1, time_ns: -1,
        telemetry: RawAndroidTouchTelemetry { tool_type: TOOL_TYPE_MOUSE, ..Default::default() },
    });

    // Unattached surface drops scroll, mouse button, and hover.
    let mut s = State::default();
    assert!(step(&mut s, scroll.clone()).is_empty());
    assert!(step(&mut s, btn_down.clone()).is_empty());
    assert!(step(&mut s, hover.clone()).is_empty());
    assert_eq!(s.mouse_buttons, 0);

    // Attach, press a button, then detach for config change: clears mouse_buttons and drops late input.
    let attached = step(&mut s, Event::SurfaceCreated { width_px: 400, height_px: 600, scale: 2.0, dark: false });
    assert!(!attached.is_empty());
    let down_fx: Vec<_> = step(&mut s, btn_down.clone()).into_iter().collect();
    assert!(down_fx.iter().any(|e| matches!(e, Effect::PointerButton { pressed: true, .. })));
    assert_eq!(s.mouse_buttons, BUTTON_SECONDARY);

    let detach_fx: Vec<_> = step(&mut s, Event::DetachForConfigChange).into_iter().collect();
    assert!(detach_fx.contains(&Effect::PointerCancel), "detaching with held button must cancel pointer capture");
    assert!(detach_fx.contains(&Effect::DetachHost));
    assert_eq!(s.mouse_buttons, 0, "detaching must clear held mouse buttons");

    assert!(step(&mut s, scroll.clone()).is_empty());
    assert!(step(&mut s, btn_down.clone()).is_empty());
    assert!(step(&mut s, hover.clone()).is_empty());
    assert_eq!(s.mouse_buttons, 0);

    // Destroyed host drops all late scroll, mouse button, and hover events.
    let destroy_fx: Vec<_> = step(&mut s, Event::Destroy).into_iter().collect();
    assert!(destroy_fx.contains(&Effect::Shutdown));
    assert!(step(&mut s, scroll).is_empty());
    assert!(step(&mut s, btn_down).is_empty());
    assert!(step(&mut s, hover).is_empty());
}

#[test]
fn android_mouse_hover_click_drag_and_wheel_share_logical_coordinates_at_2x_zoom() {
    use std::sync::{Arc, Mutex};
    use super::machine::{Event, State};
    use super::stack::PageStack;
    use super::touch::{BUTTON_PRIMARY, RawAndroidScroll};
    use crate::el::{Cursor, PointerEvent, Tx};
    use crate::{App, AppSpec, WheelEvent, WindowSpec};

    #[derive(Default)]
    struct Log { moves: Vec<PointerEvent>, clicks: Vec<Option<PointerEvent>>, wheels: Vec<WheelEvent> }
    #[derive(Default)]
    struct AppS { log: Arc<Mutex<Log>> }

    let log = Arc::new(Mutex::new(Log::default()));
    let log_init = Arc::clone(&log);
    let app = App::new(AppSpec::new("ZoomMouse", (360.0, 640.0), AppS::default, |_, cx: &mut Cx<AppS>| {
        cx.zoom(2.0);
        col().size(180.0, 320.0)
            .child(el().key("top").size(180.0, 80.0).hit())
            .child(
                el().key("target").size(180.0, 100.0).hit().cursor(Cursor::Pointer)
                    .on_pointer_move_local(|s: &mut AppS, ev: PointerEvent, _| s.log.lock().unwrap().moves.push(ev))
                    .on_press(|s: &mut AppS, tx: &mut Tx| s.log.lock().unwrap().clicks.push(tx.press_point()))
                    .on_wheel(|s: &mut AppS, ev: WheelEvent, _| { s.log.lock().unwrap().wheels.push(ev); true }),
            )
    }))
    .init(move || AppS { log: log_init });

    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);

    let (mut machine, scale) = (State::default(), 2.0f32);
    let mouse_ev = |a, b, x, y, t| mouse_touch_ev(scale, a, b, x, y, t);
    drive_android_stack(&mut machine, &mut stack, Event::Started);
    drive_android_stack(&mut machine, &mut stack, Event::Resumed);
    drive_android_stack(&mut machine, &mut stack, Event::SurfaceCreated { width_px: 720, height_px: 1280, scale, dark: true });
    stack.step_top_frame(0.0);
    assert_eq!(stack.top_runtime_core().unwrap().zoom(), 2.0);

    // Window dp (120, 220) at 2.0x zoom maps to logical view (60, 110) and target-local (60, 30).
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_HOVER_MOVE, 0, 120.0, 220.0, 10));
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(stack.top_cursor(), Cursor::Pointer);
    assert_eq!(stack.top_runtime_core().unwrap().pointer(), Some((60.0, 110.0)));
    let hover = *log.lock().unwrap().moves.last().expect("hover move delivered");
    assert_eq!((hover.window_x, hover.window_y, hover.x, hover.y), (60.0, 110.0, 60.0, 30.0));

    // Primary click at the exact same window dp lands on the exact same logical and local coordinate.
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_DOWN, BUTTON_PRIMARY, 120.0, 220.0, 20));
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_UP, 0, 120.0, 220.0, 30));
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(stack.top_runtime_core().unwrap().pointer(), Some((60.0, 110.0)));
    let click = log.lock().unwrap().clicks.pop().flatten().expect("click press_point");
    assert_eq!((click.window_x, click.window_y, click.x, click.y), (60.0, 110.0, 60.0, 30.0));

    // Mouse drag move to window dp (140, 250) lands on logical view (70, 125) and local (70, 45).
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_DOWN, BUTTON_PRIMARY, 120.0, 220.0, 40));
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_MOVE, BUTTON_PRIMARY, 140.0, 250.0, 50));
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(stack.top_runtime_core().unwrap().pointer(), Some((70.0, 125.0)));
    let drag_move = *log.lock().unwrap().moves.last().expect("drag move delivered");
    assert_eq!((drag_move.window_x, drag_move.window_y, drag_move.x, drag_move.y, drag_move.pressing), (70.0, 125.0, 70.0, 45.0, true));
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_UP, 0, 140.0, 250.0, 60));
    stack.step_top_frame(1.0 / 60.0);

    // Wheel at window dp (120, 220) lands on the exact same logical (60, 110) and local (60, 30) coordinate.
    drive_android_stack(&mut machine, &mut stack, Event::Scroll(RawAndroidScroll {
        x_px: 120.0 * scale, y_px: 220.0 * scale, h_scroll: 0.0, v_scroll: -1.0,
        h_factor_px: 64.0 * scale, v_factor_px: 64.0 * scale, meta_state: 0,
    }));
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(stack.top_runtime_core().unwrap().pointer(), Some((60.0, 110.0)));
    let wheel = *log.lock().unwrap().wheels.last().expect("wheel delivered");
    assert_eq!((wheel.x, wheel.y), (60.0, 30.0));
    assert_eq!((hover.x, hover.y), (click.x, click.y));
    assert_eq!((click.x, click.y), (wheel.x, wheel.y));
}

#[test]
fn android_surface_loss_mid_mouse_drag_cancels_pointer_capture_and_recovers() {
    use std::sync::{Arc, Mutex};
    use super::machine::{Effect, Event, State};
    use super::stack::PageStack;
    use super::touch::BUTTON_PRIMARY;
    use crate::el::{Drag, Phase};
    use crate::{App, AppSpec, WindowSpec};

    #[derive(Default)]
    struct Log { drags: Vec<(Phase, bool)>, clicks: usize }
    #[derive(Default)]
    struct AppS { log: Arc<Mutex<Log>> }

    let log = Arc::new(Mutex::new(Log::default()));
    let log_init = Arc::clone(&log);
    let app = App::new(AppSpec::new("SurfaceDrag", (360.0, 640.0), AppS::default, |_, _| {
        col().size(360.0, 640.0)
            .child(
                el().key("drag").size(360.0, 200.0).hit()
                    .on_drag(|s: &mut AppS, d: &mut Drag, _| s.log.lock().unwrap().drags.push((d.phase, d.cancelled()))),
            )
            .child(el().key("btn").size(360.0, 100.0).hit().on_press(|s: &mut AppS| s.log.lock().unwrap().clicks += 1))
    }))
    .init(move || AppS { log: log_init });

    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);

    let (mut machine, scale) = (State::default(), 2.0f32);
    let mouse_ev = |a, b, x, y, t| mouse_touch_ev(scale, a, b, x, y, t);
    drive_android_stack(&mut machine, &mut stack, Event::Started);
    drive_android_stack(&mut machine, &mut stack, Event::Resumed);
    drive_android_stack(&mut machine, &mut stack, Event::SurfaceCreated { width_px: 720, height_px: 1280, scale, dark: true });
    stack.step_top_frame(0.0);

    // Start and move an active primary mouse drag, then lose the surface mid-drag.
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_DOWN, BUTTON_PRIMARY, 100.0, 80.0, 10));
    stack.step_top_frame(1.0 / 60.0);
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_MOVE, BUTTON_PRIMARY, 160.0, 100.0, 20));
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(machine.mouse_buttons, BUTTON_PRIMARY);
    assert!(stack.top_runtime_core().unwrap().pressing());
    assert_eq!(log.lock().unwrap().drags, [(Phase::Down, false), (Phase::Move, false)]);

    let loss_fx = drive_android_stack(&mut machine, &mut stack, Event::SurfaceDestroyed);
    assert!(loss_fx.contains(&Effect::PointerCancel), "SurfaceDestroyed mid-drag must emit PointerCancel");
    assert!(loss_fx.contains(&Effect::DetachSurface));
    assert_eq!(machine.mouse_buttons, 0);
    assert!(!stack.top_runtime_core().unwrap().pressing(), "pointer capture must not stay stuck");

    // Recreate the surface: drag gets cancelled Up, late moves do not resume it, fresh clicks work.
    drive_android_stack(&mut machine, &mut stack, Event::SurfaceCreated { width_px: 720, height_px: 1280, scale, dark: true });
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(log.lock().unwrap().drags, [(Phase::Down, false), (Phase::Move, false), (Phase::Up, true)]);

    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_MOVE, 0, 180.0, 110.0, 30));
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(log.lock().unwrap().drags.len(), 3, "stale drag must not keep receiving moves after surface loss");

    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_DOWN, BUTTON_PRIMARY, 100.0, 250.0, 40));
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_UP, 0, 100.0, 250.0, 50));
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(log.lock().unwrap().clicks, 1, "fresh click must succeed after surface recreation");

    // Pause and Destroy while holding a button also emit PointerCancel cleanly.
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_DOWN, BUTTON_PRIMARY, 100.0, 80.0, 60));
    stack.step_top_frame(1.0 / 60.0);
    let pause_fx = drive_android_stack(&mut machine, &mut stack, Event::Paused);
    assert!(pause_fx.contains(&Effect::PointerCancel), "Paused mid-drag must emit PointerCancel");
    assert_eq!(machine.mouse_buttons, 0);
    assert!(!stack.top_runtime_core().unwrap().pressing());
    drive_android_stack(&mut machine, &mut stack, Event::Resumed);
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(
        log.lock().unwrap().drags,
        [(Phase::Down, false), (Phase::Move, false), (Phase::Up, true), (Phase::Down, false), (Phase::Up, true)],
        "PointerCancel + SetActive(false) must deliver cancelled Up exactly once",
    );

    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_DOWN, BUTTON_PRIMARY, 100.0, 80.0, 70));
    let destroy_fx = drive_android_stack(&mut machine, &mut stack, Event::Destroy);
    assert!(destroy_fx.contains(&Effect::PointerCancel), "Destroy mid-drag must emit PointerCancel");
    assert!(destroy_fx.contains(&Effect::Shutdown));
    assert_eq!(machine.mouse_buttons, 0);
}

#[test]
fn android_finger_and_stylus_touch_share_logical_coordinates_and_scaled_contact_size_at_2x_zoom() {
    use std::sync::{Arc, Mutex};
    use super::machine::{Event, State};
    use super::stack::PageStack;
    use super::touch::{RawAndroidTouchTelemetry, TOOL_TYPE_FINGER, TOOL_TYPE_STYLUS};
    use crate::el::{PointerEvent, PointerKind, Tx};
    use crate::{App, AppSpec, WindowSpec};

    #[derive(Default)]
    struct Log { presses: Vec<Option<PointerEvent>>, moves: Vec<PointerEvent> }
    #[derive(Default)]
    struct AppS { log: Arc<Mutex<Log>> }

    let log = Arc::new(Mutex::new(Log::default()));
    let log_init = Arc::clone(&log);
    let app = App::new(AppSpec::new("ZoomTouch", (360.0, 640.0), AppS::default, |_, cx: &mut Cx<AppS>| {
        cx.zoom(2.0);
        col().size(180.0, 320.0)
            .child(el().key("top").size(180.0, 80.0).hit())
            .child(
                el().key("target").size(180.0, 100.0).hit()
                    .on_pointer_move_local(|s: &mut AppS, ev: PointerEvent, _| s.log.lock().unwrap().moves.push(ev))
                    .on_press(|s: &mut AppS, tx: &mut Tx| s.log.lock().unwrap().presses.push(tx.press_point())),
            )
    }))
    .init(move || AppS { log: log_init });

    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);

    let (mut machine, scale) = (State::default(), 2.0f32);
    drive_android_stack(&mut machine, &mut stack, Event::Started);
    drive_android_stack(&mut machine, &mut stack, Event::Resumed);
    drive_android_stack(&mut machine, &mut stack, Event::SurfaceCreated { width_px: 720, height_px: 1280, scale, dark: true });
    stack.step_top_frame(0.0);
    assert_eq!(stack.top_runtime_core().unwrap().zoom(), 2.0);

    let touch_ev = |action, id, x_dp, y_dp, t, telemetry| Event::Touch(super::touch::RawAndroidTouch {
        action, flags: 0, pointer_id: id, x_px: x_dp * scale, y_px: y_dp * scale, time_ms: t, time_ns: -1, telemetry,
    });

    // Finger tap at window dp (120, 220) -> logical (60, 110), local (60, 30); contact 48x32 px -> 24x16 dp -> 8x12 view pt.
    let finger_tel = RawAndroidTouchTelemetry {
        tool_type: TOOL_TYPE_FINGER, pressure: 0.6, touch_major_px: 48.0, touch_minor_px: 32.0, ..Default::default()
    };
    drive_android_stack(&mut machine, &mut stack, touch_ev(ACTION_DOWN, 3, 120.0, 220.0, 10, finger_tel));
    drive_android_stack(&mut machine, &mut stack, touch_ev(ACTION_UP, 3, 120.0, 220.0, 20, finger_tel));
    stack.step_top_frame(1.0 / 60.0);
    let finger = log.lock().unwrap().presses.pop().flatten().expect("finger press_point");
    assert_eq!((finger.pointer_kind(), finger.pointer_id(), finger.touch()), (PointerKind::Touch, 3, true));
    assert_eq!((finger.window_x, finger.window_y, finger.x, finger.y), (60.0, 110.0, 60.0, 30.0));
    let [fw, fh] = finger.metrics().and_then(|m| m.contact_size).expect("finger contact_size");
    assert!((fw - 8.0).abs() < 1e-3 && (fh - 12.0).abs() < 1e-3, "got ({fw}, {fh})");

    // Stylus hover + tap at the same window dp (120, 220) -> logical (60, 110), local (60, 30); contact 24x16 px -> 4x6 view pt.
    let stylus_tel = RawAndroidTouchTelemetry {
        tool_type: TOOL_TYPE_STYLUS, pressure: 0.75, touch_major_px: 24.0, touch_minor_px: 16.0, ..Default::default()
    };
    drive_android_stack(&mut machine, &mut stack, touch_ev(ACTION_HOVER_MOVE, 7, 120.0, 220.0, 480, stylus_tel));
    stack.step_top_frame(1.0 / 60.0);
    let hover = *log.lock().unwrap().moves.last().expect("stylus hover move");
    assert_eq!((hover.pointer_kind(), hover.touch()), (PointerKind::Pen, false));
    assert_eq!((hover.window_x, hover.window_y, hover.x, hover.y), (60.0, 110.0, 60.0, 30.0));
    let [hw, hh] = hover.metrics().and_then(|m| m.contact_size).expect("stylus hover contact_size");
    assert!((hw - 4.0).abs() < 1e-3 && (hh - 6.0).abs() < 1e-3, "got ({hw}, {hh})");

    drive_android_stack(&mut machine, &mut stack, touch_ev(ACTION_DOWN, 7, 120.0, 220.0, 500, stylus_tel));
    drive_android_stack(&mut machine, &mut stack, touch_ev(ACTION_UP, 7, 120.0, 220.0, 520, stylus_tel));
    stack.step_top_frame(1.0 / 60.0);
    let stylus = log.lock().unwrap().presses.pop().flatten().expect("stylus press_point");
    assert_eq!((stylus.pointer_kind(), stylus.pointer_id(), stylus.touch()), (PointerKind::Pen, 7, false));
    assert_eq!((stylus.window_x, stylus.window_y, stylus.x, stylus.y), (60.0, 110.0, 60.0, 30.0));
    let [sw, sh] = stylus.metrics().and_then(|m| m.contact_size).expect("stylus contact_size");
    assert!((sw - 4.0).abs() < 1e-3 && (sh - 6.0).abs() < 1e-3, "got ({sw}, {sh})");
    let core = stack.top_runtime_core().unwrap();
    assert!(!core.touching() && !core.pressing());
}

#[test]
fn android_touch_stylus_mouse_and_wheel_honor_custom_pointer_map_and_off_plane_release() {
    use std::sync::{Arc, Mutex};
    use super::machine::{Event, State};
    use super::stack::PageStack;
    use super::touch::{BUTTON_PRIMARY, RawAndroidScroll, RawAndroidTouchTelemetry, TOOL_TYPE_FINGER, TOOL_TYPE_STYLUS};
    use crate::el::{Cursor, Drag, Phase, PointerEvent, PointerKind, Tx};
    use crate::{App, AppSpec, WheelEvent, WindowSpec};

    #[derive(Default)]
    struct Log { hovered: bool, presses: Vec<(PointerKind, (f32, f32))>, wheels: Vec<(f32, f32)>, drags: Vec<(PointerKind, Phase, bool)> }
    #[derive(Default)]
    struct AppS { log: Arc<Mutex<Log>> }

    let log = Arc::new(Mutex::new(Log::default()));
    let log_init = Arc::clone(&log);
    let app = App::new(AppSpec::new("MapInput", (360.0, 640.0), AppS::default, |_, _| {
        col().size(200.0, 300.0)
            .child(
                el().key("btn").size(100.0, 100.0).hit().cursor(Cursor::Pointer)
                    .on_hover_change(|s: &mut AppS, h, _| s.log.lock().unwrap().hovered = h)
                    .on_press(|s: &mut AppS, tx: &mut Tx| {
                        let p: PointerEvent = tx.press_point().expect("press_point");
                        s.log.lock().unwrap().presses.push((p.pointer_kind(), (p.window_x, p.window_y)));
                    })
                    .on_wheel(|s: &mut AppS, ev: WheelEvent, _| { s.log.lock().unwrap().wheels.push((ev.x, ev.y)); true }),
            )
            .child(
                el().key("drag").size(100.0, 100.0).hit()
                    .on_drag(|s: &mut AppS, d: &mut Drag, _| s.log.lock().unwrap().drags.push((d.pointer_kind(), d.phase, d.cancelled()))),
            )
    }))
    .init(move || AppS { log: log_init })
    .map_pointer(|_: &AppS, (x, y)| (x >= 100.0 && y >= 50.0).then_some((x - 100.0, y - 50.0)));

    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);

    let (mut machine, scale) = (State::default(), 2.0f32);
    let mouse_ev = |a, b, x, y, t| mouse_touch_ev(scale, a, b, x, y, t);
    let contact_ev = |action, id, tool_type, x_dp, y_dp, t| Event::Touch(super::touch::RawAndroidTouch {
        action, flags: 0, pointer_id: id, x_px: x_dp * scale, y_px: y_dp * scale, time_ms: t, time_ns: -1,
        telemetry: RawAndroidTouchTelemetry { tool_type, ..Default::default() },
    });
    drive_android_stack(&mut machine, &mut stack, Event::Started);
    drive_android_stack(&mut machine, &mut stack, Event::Resumed);
    drive_android_stack(&mut machine, &mut stack, Event::SurfaceCreated { width_px: 720, height_px: 1280, scale, dark: true });
    stack.step_top_frame(0.0);

    // Mouse hover and wheel map (140, 90) -> (40, 40) and leave/drop off-plane (20, 90).
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_HOVER_MOVE, 0, 140.0, 90.0, 10));
    stack.step_top_frame(1.0 / 60.0);
    assert!(log.lock().unwrap().hovered && stack.top_cursor() == Cursor::Pointer);
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_HOVER_MOVE, 0, 20.0, 90.0, 20));
    stack.step_top_frame(1.0 / 60.0);
    assert!(!log.lock().unwrap().hovered && stack.top_runtime_core().unwrap().pointer().is_none());

    for (x_dp, y_dp) in [(140.0, 90.0), (20.0, 90.0)] {
        drive_android_stack(&mut machine, &mut stack, Event::Scroll(RawAndroidScroll {
            x_px: x_dp * scale, y_px: y_dp * scale, h_scroll: 0.0, v_scroll: -1.0,
            h_factor_px: 64.0 * scale, v_factor_px: 64.0 * scale, meta_state: 0,
        }));
    }
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(log.lock().unwrap().wheels, [(40.0, 40.0)]);

    // Mouse press off-plane is ignored; drag released off-plane ends cleanly; btn press released off-plane does not click.
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_DOWN, BUTTON_PRIMARY, 20.0, 90.0, 30));
    assert!(!stack.top_runtime_core().unwrap().pressing());
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_UP, 0, 20.0, 90.0, 35));
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_DOWN, BUTTON_PRIMARY, 140.0, 190.0, 40));
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_MOVE, BUTTON_PRIMARY, 160.0, 200.0, 45));
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_MOVE, BUTTON_PRIMARY, 20.0, 90.0, 50));
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_UP, 0, 20.0, 90.0, 55));
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_DOWN, BUTTON_PRIMARY, 140.0, 90.0, 60));
    drive_android_stack(&mut machine, &mut stack, mouse_ev(ACTION_UP, 0, 20.0, 90.0, 65));
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(log.lock().unwrap().drags.last(), Some(&(PointerKind::Mouse, Phase::Up, false)));
    assert!(log.lock().unwrap().presses.is_empty());
    let core = stack.top_runtime_core().unwrap();
    assert!(!core.pressing() && !core.pointer_captured() && core.pointer().is_none());

    // Stylus tap maps to (40, 40); stylus press released off-plane releases cleanly without clicking.
    drive_android_stack(&mut machine, &mut stack, contact_ev(ACTION_DOWN, 2, TOOL_TYPE_STYLUS, 140.0, 90.0, 100));
    drive_android_stack(&mut machine, &mut stack, contact_ev(ACTION_UP, 2, TOOL_TYPE_STYLUS, 140.0, 90.0, 120));
    drive_android_stack(&mut machine, &mut stack, contact_ev(ACTION_DOWN, 2, TOOL_TYPE_STYLUS, 140.0, 90.0, 200));
    drive_android_stack(&mut machine, &mut stack, contact_ev(ACTION_MOVE, 2, TOOL_TYPE_STYLUS, 20.0, 90.0, 210));
    drive_android_stack(&mut machine, &mut stack, contact_ev(ACTION_UP, 2, TOOL_TYPE_STYLUS, 20.0, 90.0, 220));
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(log.lock().unwrap().presses, [(PointerKind::Pen, (40.0, 40.0))]);
    let core = stack.top_runtime_core().unwrap();
    assert!(!core.pressing() && !core.pointer_captured());

    // Untracked off-plane finger lift does not cancel the active primary finger; tracked off-plane lift cancels cleanly.
    drive_android_stack(&mut machine, &mut stack, contact_ev(ACTION_DOWN, 5, TOOL_TYPE_FINGER, 140.0, 90.0, 300));
    drive_android_stack(&mut machine, &mut stack, contact_ev(ACTION_POINTER_DOWN | (1 << 8), 9, TOOL_TYPE_FINGER, 20.0, 90.0, 310));
    drive_android_stack(&mut machine, &mut stack, contact_ev(ACTION_POINTER_UP | (1 << 8), 9, TOOL_TYPE_FINGER, 20.0, 90.0, 320));
    assert!(stack.top_runtime_core().unwrap().touching(), "untracked off-plane lift must not cancel active finger");
    drive_android_stack(&mut machine, &mut stack, contact_ev(ACTION_UP, 5, TOOL_TYPE_FINGER, 140.0, 90.0, 330));
    drive_android_stack(&mut machine, &mut stack, contact_ev(ACTION_DOWN, 6, TOOL_TYPE_FINGER, 140.0, 90.0, 400));
    drive_android_stack(&mut machine, &mut stack, contact_ev(ACTION_MOVE, 6, TOOL_TYPE_FINGER, 20.0, 90.0, 410));
    assert!(stack.top_runtime_core().unwrap().touching());
    drive_android_stack(&mut machine, &mut stack, contact_ev(ACTION_UP, 6, TOOL_TYPE_FINGER, 20.0, 90.0, 420));
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(log.lock().unwrap().presses, [(PointerKind::Pen, (40.0, 40.0)), (PointerKind::Touch, (40.0, 40.0))]);
    let core = stack.top_runtime_core().unwrap();
    assert!(!core.touching() && !core.pressing() && !core.pointer_captured());
}
