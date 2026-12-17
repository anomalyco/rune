//! Thin `wasm_bindgen` bridge reading W3C Pointer Events Level 3 telemetry captured in `bridge.js`.

use crate::platform::web::app::WebAppExt as _;
use wasm_bindgen::{JsValue, prelude::*};

use super::app::WebApp;
use super::web_math::pointer_telemetry::{
    TELEMETRY_LEN, WEB_GESTURE_LEN, WebGestureEvent, decode_web_gesture,
    decode_web_pointer_telemetry, web_touch_phase_code,
};
use crate::el::PointerTelemetry;

#[wasm_bindgen(module = "/src/platform/web/bridge.js")]
extern "C" {
    #[wasm_bindgen(js_name = takePointerTelemetry)]
    fn take_pointer_telemetry(handle: &JsValue, is_move: bool, out: &mut [f64]) -> bool;
    #[wasm_bindgen(js_name = takeTouchTelemetry)]
    fn take_touch_telemetry(handle: &JsValue, id: f64, out: &mut [f64], phase: u8) -> f64;
    #[wasm_bindgen(js_name = takeWebGesture)]
    fn take_web_gesture_js(handle: &JsValue, out: &mut [f64]) -> bool;
    #[wasm_bindgen(js_name = isWebGestureActive)]
    fn is_web_gesture_active_js(handle: &JsValue) -> bool;
}

/// Reads the captured telemetry for a browser mouse/pen `pointermove` (`is_move = true`) or
/// `pointerdown`/`pointerup` (`is_move = false`), scaled into logical view points by `zoom`.
pub(super) fn take_cursor(handle: &JsValue, is_move: bool, zoom: f32) -> Option<PointerTelemetry> {
    let mut buf = [f64::NAN; TELEMETRY_LEN];
    take_pointer_telemetry(handle, is_move, &mut buf)
        .then(|| decode_web_pointer_telemetry(&buf, zoom))
        .flatten()
}

/// Pops the matching captured touch timestamp (ms) and W3C telemetry snapshot for pointer `id`
/// and `phase`, draining stale `Moved` samples for `id` on `Ended` / `Cancelled`.
pub(super) fn take_touch(
    handle: &JsValue,
    id: f64,
    phase: rune_window::event::TouchPhase,
    zoom: f32,
) -> (f64, Option<PointerTelemetry>) {
    let mut buf = [f64::NAN; TELEMETRY_LEN];
    let ts_ms = take_touch_telemetry(handle, id, &mut buf, web_touch_phase_code(phase));
    (ts_ms, decode_web_pointer_telemetry(&buf, zoom))
}

/// Pops the oldest queued Safari/WebKit trackpad `GestureEvent` sample, if any.
pub(super) fn take_web_gesture(handle: &JsValue) -> Option<WebGestureEvent> {
    let mut buf = [f64::NAN; WEB_GESTURE_LEN];
    take_web_gesture_js(handle, &mut buf).then(|| decode_web_gesture(&buf)).flatten()
}

/// Whether a Safari/WebKit trackpad `GestureEvent` is currently forwarding scale/rotation phases.
pub(super) fn is_web_gesture_active(handle: &JsValue) -> bool {
    is_web_gesture_active_js(handle)
}

/// Observes a physical cursor move (`mouse` or `pen`) with its captured W3C telemetry scoped.
pub(super) fn observe_cursor(app: &mut dyn WebApp, handle: &JsValue, x: f64, y: f64) -> bool {
    let tel = take_cursor(handle, true, app.rt().zoom());
    let prev = app.rt_mut().replace_pointer_telemetry(tel);
    let changed = app.observe_physical_pointer(x, y);
    let _ = app.rt_mut().replace_pointer_telemetry(prev);
    changed
}

/// Dispatches a mouse/pen button event with its captured W3C telemetry scoped.
pub(super) fn mouse_button(
    app: &mut dyn WebApp,
    handle: &JsValue,
    input: crate::input::host_events::MouseButtonInput,
    control_click: &mut bool,
) -> crate::input::host_events::ButtonAction {
    let tel = take_cursor(handle, false, app.rt().zoom());
    let prev = app.rt_mut().replace_pointer_telemetry(tel);
    let action = app.mouse_button(input, control_click);
    let _ = app.rt_mut().replace_pointer_telemetry(prev);
    action
}
