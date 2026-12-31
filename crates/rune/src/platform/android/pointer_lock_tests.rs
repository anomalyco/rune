//! Unit tests for Android API 26+ declarative pointer lock (`El::pointer_lock`).

use std::sync::{Arc, Mutex};

use super::machine::{self, Effect, Event, State};
use super::page::StackEnv;
use super::stack::PageStack;
use super::touch::{
    ACTION_CANCEL, ACTION_DOWN, ACTION_HOVER_EXIT, ACTION_UP, BUTTON_PRIMARY, BUTTON_SECONDARY,
    POINTER_CAPTURE_MIN_API, RawAndroidMouseButton, RawAndroidScroll, RawAndroidTouch,
    RawAndroidTouchTelemetry, TOOL_TYPE_FINGER, TOOL_TYPE_MOUSE, decode_android_pointer_motion,
    pointer_lock_supported_for_api,
};
use crate::runtime::LockEffect;
use crate::{App, AppSpec, Cx, El, Key, KeyEvent, WheelEvent, WindowSpec, col, el};

#[derive(Default, Debug)]
struct Log {
    locked_seen: bool,
    motions: Vec<[f32; 2]>,
    primary: usize,
    secondary: usize,
    wheels: Vec<(f32, f32, f32)>,
}

struct AppState {
    log: Arc<Mutex<Log>>,
}

fn view(s: &AppState, cx: &mut Cx<AppState>) -> El {
    s.log.lock().unwrap().locked_seen = cx.pointer_locked();
    col()
        .w_full()
        .h_full()
        // Offset the viewport away from (0, 0) so captured (0, 0) button/scroll events only hit it
        // when routed through the frozen press point.
        .child(el().key("spacer").w_full().h(60.0))
        .child(
            el()
                .key("viewport")
                .w_full()
                .h(200.0)
                .on_press(|s: &mut AppState| s.log.lock().unwrap().primary += 1)
                .on_secondary_press(|s: &mut AppState, _, _| s.log.lock().unwrap().secondary += 1)
                .on_wheel(|s: &mut AppState, ev: WheelEvent, _| {
                    s.log.lock().unwrap().wheels.push((ev.x, ev.y, ev.dy));
                    true
                })
                .pointer_lock(|s: &mut AppState, delta, _| {
                    s.log.lock().unwrap().motions.push(delta);
                }),
        )
}

fn make_app(log: Arc<Mutex<Log>>) -> App<AppState> {
    App::new(AppSpec::new(
        "PointerLock",
        (360.0, 800.0),
        || AppState { log: Arc::new(Mutex::new(Log::default())) },
        view,
    ))
    .init(move || AppState { log })
}

fn drive(m: &mut State, st: &mut PageStack, ev: Event) -> Vec<Effect> {
    let fx: Vec<_> = machine::step(m, ev).into_iter().collect();
    for effect in &fx {
        match effect {
            Effect::AttachSurface { viewport, scale } => st.set_viewport(*viewport, *scale),
            Effect::DetachSurface => {
                let _ = st.pointer_capture_changed(false);
            }
            Effect::SetVisible(visible) => st.set_host_visible(*visible),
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
            Effect::PointerMotion { dx, dy } => st.pointer_motion(*dx, *dy),
            Effect::PointerCaptureChanged(captured) => {
                let _ = st.pointer_capture_changed(*captured);
            }
            _ => {}
        }
    }
    fx
}

fn mouse_ev(scale: f32, action: i32, button_state: i32, x_dp: f32, y_dp: f32) -> Event {
    Event::Touch(RawAndroidTouch {
        action,
        flags: 0,
        pointer_id: 0,
        x_px: x_dp * scale,
        y_px: y_dp * scale,
        time_ms: 10,
        time_ns: -1,
        telemetry: RawAndroidTouchTelemetry {
            tool_type: TOOL_TYPE_MOUSE,
            button_state,
            ..Default::default()
        },
    })
}

fn setup(supported: bool, scale: f32) -> (State, PageStack, Arc<Mutex<Log>>) {
    let log = Arc::new(Mutex::new(Log::default()));
    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_pointer_lock_supported(supported);
    stack.set_initial(vec![WindowSpec::from_app("main", make_app(Arc::clone(&log))).into()]);
    let mut state = State::default();
    drive(&mut state, &mut stack, Event::Started);
    drive(&mut state, &mut stack, Event::Resumed);
    drive(
        &mut state,
        &mut stack,
        Event::SurfaceCreated {
            width_px: (360.0 * scale) as u32,
            height_px: (800.0 * scale) as u32,
            scale,
            dark: true,
        },
    );
    stack.step_top_frame(0.0);
    (state, stack, log)
}

#[test]
fn api_level_gate_and_relative_motion_decoding() {
    assert_eq!(POINTER_CAPTURE_MIN_API, 26);
    assert!(!pointer_lock_supported_for_api(22));
    assert!(!pointer_lock_supported_for_api(25));
    assert!(pointer_lock_supported_for_api(26));
    assert!(pointer_lock_supported_for_api(37));
    assert!(!StackEnv::default().pointer_lock_supported);

    assert_eq!(decode_android_pointer_motion(20.0, -10.0, 2.0), Some((10.0, -5.0)));
    assert_eq!(decode_android_pointer_motion(12.0, -0.0, 1.5), Some((8.0, 0.0)));
    assert_eq!(decode_android_pointer_motion(6.0, 4.0, 0.0), Some((6.0, 4.0)));
    assert_eq!(decode_android_pointer_motion(0.0, 0.0, 2.0), None);
    assert_eq!(decode_android_pointer_motion(f32::NAN, 1.0, 2.0), None);
    assert_eq!(decode_android_pointer_motion(1.0, f32::INFINITY, 2.0), None);
}

#[test]
fn async_capture_handoff_motion_buttons_scroll_and_release() {
    let scale = 2.0;
    let (mut state, mut stack, log) = setup(true, scale);

    // Primary mouse press inside the viewport (y = 120 is inside 60..260) requests async capture.
    drive(&mut state, &mut stack, mouse_ev(scale, ACTION_DOWN, BUTTON_PRIMARY, 100.0, 120.0));
    assert_eq!(stack.take_pointer_lock_effect(), Some(LockEffect::Grab));
    assert!(!stack.top_runtime_core().unwrap().pointer_locked());

    // Motion before Android confirms capture is ignored.
    drive(&mut state, &mut stack, Event::PointerMotion { dx_px: 40.0, dy_px: 0.0 });
    stack.step_top_frame(0.0);
    assert!(log.lock().unwrap().motions.is_empty());
    assert!(!log.lock().unwrap().locked_seen);

    // Android cancels the uncaptured SOURCE_MOUSE stream and exits hover during capture handoff;
    // held button tracking clears without cancelling the pending lock or frozen press point.
    drive(&mut state, &mut stack, mouse_ev(scale, ACTION_HOVER_EXIT, 0, 100.0, 120.0));
    drive(&mut state, &mut stack, mouse_ev(scale, ACTION_CANCEL, 0, 100.0, 120.0));
    assert_eq!(state.mouse_buttons, 0);
    assert_eq!(stack.take_pointer_lock_effect(), None);
    assert_eq!(stack.top_runtime_core().unwrap().pointer(), Some((100.0, 120.0)));

    // Android grants pointer capture.
    drive(&mut state, &mut stack, Event::PointerCaptureChanged(true));
    assert_eq!(stack.take_pointer_lock_effect(), None);
    assert!(stack.top_runtime_core().unwrap().pointer_locked());

    // Relative motion deltas divide by density and coalesce within a frame.
    drive(&mut state, &mut stack, Event::PointerMotion { dx_px: 20.0, dy_px: -6.0 });
    drive(&mut state, &mut stack, Event::PointerMotion { dx_px: 10.0, dy_px: 2.0 });
    stack.step_top_frame(0.0);
    {
        let l = log.lock().unwrap();
        assert!(l.locked_seen);
        assert_eq!(l.motions, vec![[15.0, -2.0]]);
    }

    // Captured mouse buttons and scroll arrive with (0, 0) coordinates and stay pinned to (100, 120).
    drive(
        &mut state,
        &mut stack,
        Event::MouseButton(RawAndroidMouseButton {
            pressed: true,
            pointer_id: 0,
            button_bit: BUTTON_PRIMARY,
            x_px: 0.0,
            y_px: 0.0,
        }),
    );
    drive(&mut state, &mut stack, mouse_ev(scale, ACTION_UP, 0, 0.0, 0.0));
    drive(
        &mut state,
        &mut stack,
        Event::MouseButton(RawAndroidMouseButton {
            pressed: true,
            pointer_id: 0,
            button_bit: BUTTON_SECONDARY,
            x_px: 0.0,
            y_px: 0.0,
        }),
    );
    drive(
        &mut state,
        &mut stack,
        Event::MouseButton(RawAndroidMouseButton {
            pressed: false,
            pointer_id: 0,
            button_bit: BUTTON_SECONDARY,
            x_px: 0.0,
            y_px: 0.0,
        }),
    );
    drive(
        &mut state,
        &mut stack,
        Event::Scroll(RawAndroidScroll {
            x_px: 0.0,
            y_px: 0.0,
            h_scroll: 0.0,
            v_scroll: 1.0,
            h_factor_px: 128.0,
            v_factor_px: 128.0,
            meta_state: 0,
        }),
    );
    stack.step_top_frame(0.0);
    {
        let l = log.lock().unwrap();
        assert_eq!(l.primary, 1);
        assert_eq!(l.secondary, 1);
        // WheelEvent coordinates are element-local (viewport starts below the 60 dp spacer).
        assert_eq!(l.wheels, vec![(100.0, 60.0, 64.0)]);
    }

    // Platform-initiated capture loss unlocks without owing an Ungrab.
    drive(&mut state, &mut stack, Event::PointerCaptureChanged(false));
    assert_eq!(stack.take_pointer_lock_effect(), None);
    assert!(!stack.top_runtime_core().unwrap().pointer_locked());
    drive(&mut state, &mut stack, Event::PointerMotion { dx_px: 20.0, dy_px: 0.0 });
    stack.step_top_frame(0.0);
    assert!(!log.lock().unwrap().locked_seen);
    assert_eq!(log.lock().unwrap().motions.len(), 1);

    // Unexpected grant while Ready immediately asks the view to release capture.
    drive(&mut state, &mut stack, Event::PointerCaptureChanged(true));
    assert!(!stack.top_runtime_core().unwrap().pointer_locked());
    assert_eq!(stack.take_pointer_lock_effect(), Some(LockEffect::Ungrab));
}

#[test]
fn escape_pause_and_detach_release_pointer_lock() {
    let scale = 2.0;
    let (mut state, mut stack, _log) = setup(true, scale);

    // Capture and release via Escape.
    drive(&mut state, &mut stack, mouse_ev(scale, ACTION_DOWN, BUTTON_PRIMARY, 100.0, 120.0));
    assert_eq!(stack.take_pointer_lock_effect(), Some(LockEffect::Grab));
    drive(&mut state, &mut stack, mouse_ev(scale, ACTION_UP, 0, 100.0, 120.0));
    drive(&mut state, &mut stack, Event::PointerCaptureChanged(true));
    assert!(stack.top_runtime_core().unwrap().pointer_locked());

    stack.send_key_top(KeyEvent::from(Key::Escape));
    stack.step_top_frame(0.0);
    assert!(!stack.top_runtime_core().unwrap().pointer_locked());
    assert_eq!(stack.take_pointer_lock_effect(), Some(LockEffect::Ungrab));

    // Re-capture and release via Activity pause (focus loss).
    drive(&mut state, &mut stack, mouse_ev(scale, ACTION_DOWN, BUTTON_PRIMARY, 100.0, 120.0));
    assert_eq!(stack.take_pointer_lock_effect(), Some(LockEffect::Grab));
    drive(&mut state, &mut stack, mouse_ev(scale, ACTION_UP, 0, 100.0, 120.0));
    drive(&mut state, &mut stack, Event::PointerCaptureChanged(true));
    drive(&mut state, &mut stack, Event::Paused);
    assert!(!stack.top_runtime_core().unwrap().pointer_locked());
    assert_eq!(stack.take_pointer_lock_effect(), Some(LockEffect::Ungrab));

    // Resume, re-capture, and detach for config change: clears lock and drains owed effects.
    drive(&mut state, &mut stack, Event::Resumed);
    drive(&mut state, &mut stack, mouse_ev(scale, ACTION_DOWN, BUTTON_PRIMARY, 100.0, 120.0));
    assert_eq!(stack.take_pointer_lock_effect(), Some(LockEffect::Grab));
    drive(&mut state, &mut stack, Event::PointerCaptureChanged(true));
    stack.clear_pointer_capture_for_detach();
    assert!(!stack.top_runtime_core().unwrap().pointer_locked());
    assert_eq!(stack.take_pointer_lock_effect(), None);

    // Unattached surface drops relative motion without scheduling a frame.
    let mut unattached = State::default();
    assert!(machine::step(&mut unattached, Event::PointerMotion { dx_px: 10.0, dy_px: 5.0 }).is_empty());
}

#[test]
fn unsupported_api_and_finger_touch_never_request_capture() {
    let scale = 2.0;
    let (mut state, mut stack, log) = setup(false, scale);
    drive(&mut state, &mut stack, mouse_ev(scale, ACTION_DOWN, BUTTON_PRIMARY, 100.0, 120.0));
    assert_eq!(stack.take_pointer_lock_effect(), None);
    drive(&mut state, &mut stack, Event::PointerMotion { dx_px: 20.0, dy_px: 0.0 });
    stack.step_top_frame(0.0);
    assert!(!stack.top_runtime_core().unwrap().pointer_locked());
    assert!(log.lock().unwrap().motions.is_empty());

    // Even when supported, a finger touch must not request pointer capture.
    let (mut state, mut stack, _log) = setup(true, scale);
    drive(
        &mut state,
        &mut stack,
        Event::Touch(RawAndroidTouch {
            action: ACTION_DOWN,
            flags: 0,
            pointer_id: 1,
            x_px: 100.0 * scale,
            y_px: 120.0 * scale,
            time_ms: 10,
            time_ns: -1,
            telemetry: RawAndroidTouchTelemetry {
                tool_type: TOOL_TYPE_FINGER,
                ..Default::default()
            },
        }),
    );
    assert_eq!(stack.take_pointer_lock_effect(), None);
    assert!(!stack.top_runtime_core().unwrap().pointer_locked());
}

#[test]
fn closing_locked_top_page_preserves_ungrab_effect() {
    let scale = 2.0;
    let root_log = Arc::new(Mutex::new(Log::default()));
    let top_log = Arc::new(Mutex::new(Log::default()));
    let root = WindowSpec::from_app("main", make_app(root_log));
    let top_app = make_app(top_log);
    let top_handle = top_app.handle();
    let top = WindowSpec::from_app("overlay", top_app);

    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_pointer_lock_supported(true);
    stack.set_initial(vec![root.into(), top.into()]);
    let mut state = State::default();
    drive(&mut state, &mut stack, Event::Started);
    drive(&mut state, &mut stack, Event::Resumed);
    drive(
        &mut state,
        &mut stack,
        Event::SurfaceCreated { width_px: 720, height_px: 1600, scale, dark: true },
    );
    stack.step_top_frame(0.0);

    drive(&mut state, &mut stack, mouse_ev(scale, ACTION_DOWN, BUTTON_PRIMARY, 100.0, 120.0));
    assert_eq!(stack.take_pointer_lock_effect(), Some(LockEffect::Grab));
    drive(&mut state, &mut stack, Event::PointerCaptureChanged(true));
    assert!(stack.top_runtime_core().unwrap().pointer_locked());

    top_handle.close();
    assert!(stack.pump());
    assert_eq!(stack.take_pointer_lock_effect(), Some(LockEffect::Ungrab));
    assert!(!stack.top_runtime_core().unwrap().pointer_locked());
}
