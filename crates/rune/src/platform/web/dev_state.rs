//! Browser `sessionStorage` + `window.__runeDevSave` / `pagehide` bridge for `App::dev_state`
//! in `wasm32` dev builds.

use std::{cell::RefCell, rc::Weak};
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

#[wasm_bindgen(module = "/src/platform/web/dev_state.js")]
extern "C" {
    #[wasm_bindgen(js_name = devStatePathname)]
    fn dev_state_pathname() -> String;
    #[wasm_bindgen(js_name = takeDevState)]
    fn take_dev_state(key: &str) -> Option<String>;
    #[wasm_bindgen(js_name = writeDevState)]
    fn write_dev_state(key: &str, value: &str) -> bool;
    #[wasm_bindgen(js_name = clearDevState)]
    fn clear_dev_state(key: &str);
    #[wasm_bindgen(js_name = installDevStateSave)]
    fn install_dev_state_save(callback: &js_sys::Function) -> js_sys::Function;
    #[wasm_bindgen(js_name = installDevTeardown)]
    fn install_dev_teardown(request_exit: &js_sys::Function) -> js_sys::Function;
}

/// App-scoped `sessionStorage` key for this web page, app title, and optional canvas id.
pub(super) fn storage_key(title: &str, canvas_id: Option<&str>) -> String {
    let pathname = dev_state_pathname();
    crate::app::dev_state::storage_key(title, canvas_id, &pathname)
}

/// Reads and clears any stored dev-state snapshot for `key`, rejecting oversized or malformed data.
pub(super) fn take_stored(key: &str) -> Option<Vec<u8>> {
    let raw = take_dev_state(key)?;
    crate::app::dev_state::decode_payload(&raw)
}

/// Encodes and writes `bytes` to `sessionStorage` under `key`, or clears any stale entry when
/// `bytes` exceeds the size cap.
fn store_bytes(key: &str, bytes: &[u8]) {
    match crate::app::dev_state::encode_payload(bytes) {
        Some(encoded) => {
            let _ = write_dev_state(key, &encoded);
        }
        None => clear_dev_state(key),
    }
}

/// Unregisters the `window.__runeDevSave` and `pagehide` save callback when `Running` drops.
pub(super) struct Guard {
    dispose: js_sys::Function,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    _closure: Closure<dyn Fn()>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.dispose.call0(&JsValue::UNDEFINED).ok();
    }
}

/// Installs the reload save hook for a running web app with `App::dev_state` configured.
pub(super) fn install(key: String, running: Weak<RefCell<Option<super::Running>>>) -> Guard {
    let closure = Closure::<dyn Fn()>::new(move || {
        if super::panic_hook::is_panicked() { return; }
        let Some(cell) = running.upgrade() else { return };
        let _web_turn = rune_window::platform::web::enter_web_external_turn();
        let Ok(mut guard) = cell.try_borrow_mut() else { return };
        let Some(r) = guard.as_mut() else { return };
        let _island = r.panic_target.enter();
        if let Some(bytes) = r.app.save_dev_state() {
            store_bytes(&key, &bytes);
        }
    });
    let dispose = install_dev_state_save(closure.as_ref().unchecked_ref());
    let cleanup_dispose = dispose.clone();
    let _panic_cleanup = super::panic_hook::register_cleanup(move || {
        cleanup_dispose.call0(&JsValue::UNDEFINED).ok();
    });
    Guard { dispose, _panic_cleanup, _closure: closure }
}

/// Unregisters `window.__runeDevTeardown` when `Browser` exits or panics, resolving any in-flight
/// in-page dev-swap teardown promise once `Browser::exiting` finishes releasing DOM and GPU state.
pub(super) struct TeardownGuard {
    finish: js_sys::Function,
    done: bool,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    _closure: Closure<dyn Fn() -> bool>,
}

impl TeardownGuard {
    /// Signals that `Browser::exiting` completed cleanly so `reload.js` can start the new module.
    pub(super) fn complete(mut self) {
        self.done = true;
        self.finish.call1(&JsValue::UNDEFINED, &JsValue::TRUE).ok();
    }
}

impl Drop for TeardownGuard {
    fn drop(&mut self) {
        if !self.done {
            self.finish.call1(&JsValue::UNDEFINED, &JsValue::FALSE).ok();
        }
    }
}

/// Installs `window.__runeDevTeardown` for a primary web app so `--dev --watch` can request a
/// clean event-loop exit and swap the Wasm module in place without reloading the page.
pub(super) fn install_teardown(proxy: rune_window::event_loop::EventLoopProxy<super::Wake>) -> TeardownGuard {
    let closure = Closure::<dyn Fn() -> bool>::new(move || {
        if super::panic_hook::is_panicked() {
            return false;
        }
        proxy.send_event(super::Wake::DevTeardown).is_ok()
    });
    let finish = install_dev_teardown(closure.as_ref().unchecked_ref());
    let cleanup_finish = finish.clone();
    let _panic_cleanup = super::panic_hook::register_cleanup(move || {
        cleanup_finish.call1(&JsValue::UNDEFINED, &JsValue::FALSE).ok();
    });
    TeardownGuard { finish, done: false, _panic_cleanup, _closure: closure }
}
