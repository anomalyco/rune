//! Browser Fullscreen API bridge (`Tx::set_full_screen`, `Tx::toggle_full_screen`,
//! `Cx::is_full_screen`). Dispatched synchronously on input commits (`commit_requests`) to
//! preserve transient user activation; `Cx::is_full_screen` updates strictly from
//! `fullscreenchange` events via `web_math::platform_events::apply_fullscreen`.

use wasm_bindgen::prelude::*;

use crate::el::FullScreenRequest;
use crate::runtime::RuntimeCore;

#[wasm_bindgen(module = "/src/platform/web/bridge.js")]
extern "C" {
    #[wasm_bindgen(js_name = setFullScreen)]
    fn set_full_screen(handle: &JsValue, active: bool);
    #[wasm_bindgen(js_name = toggleFullScreen)]
    fn toggle_full_screen(handle: &JsValue);
}

/// Drains any pending `Tx::set_full_screen` / `Tx::toggle_full_screen` request and calls the
/// browser Fullscreen API synchronously.
pub(super) fn flush(rt: &mut RuntimeCore, bridge_handle: &JsValue) {
    match rt.take_full_screen_request() {
        Some(FullScreenRequest::Set(active)) => set_full_screen(bridge_handle, active),
        Some(FullScreenRequest::Toggle) => toggle_full_screen(bridge_handle),
        None => {}
    }
}
