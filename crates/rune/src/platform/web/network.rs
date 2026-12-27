//! Browser network reachability guard (`navigator.onLine`, `online`/`offline` window events, and
//! optional Network Information API `navigator.connection` `change` listener via `js_sys::Reflect`).

use crate::platform::web::app::WebAppExt as _;
use std::{cell::RefCell, rc::Weak};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

use crate::NetworkStatus;
use crate::platform::network::classify_web_status;

/// Reads the browser's current `navigator.onLine` and optional `navigator.connection` properties
/// via `js_sys::Reflect` and maps them into a canonical [`NetworkStatus`].
pub(super) fn current_status() -> NetworkStatus {
    let Some(window) = web_sys::window() else {
        return NetworkStatus::UNKNOWN;
    };
    let Ok(nav) = js_sys::Reflect::get(&window, &"navigator".into()) else {
        return NetworkStatus::UNKNOWN;
    };
    if nav.is_undefined() || nav.is_null() {
        return NetworkStatus::UNKNOWN;
    }
    let online = js_sys::Reflect::get(&nav, &"onLine".into())
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let connection = js_sys::Reflect::get(&nav, &"connection".into())
        .ok()
        .filter(|v| !v.is_undefined() && !v.is_null());

    let connection_type = connection.as_ref().and_then(|conn| {
        js_sys::Reflect::get(conn, &"type".into())
            .ok()
            .and_then(|v| v.as_string())
    });
    let save_data = connection
        .as_ref()
        .and_then(|conn| {
            js_sys::Reflect::get(conn, &"saveData".into())
                .ok()
                .and_then(|v| v.as_bool())
        })
        .unwrap_or(false);

    classify_web_status(online, connection_type.as_deref(), save_data)
}

fn call_event_listener(target: &JsValue, method: &str, event: &str, handler: &JsValue) {
    let Ok(func_val) = js_sys::Reflect::get(target, &method.into()) else {
        return;
    };
    let Ok(func) = func_val.dyn_into::<js_sys::Function>() else {
        return;
    };
    if func.call2(target, &event.into(), handler).is_err() {
        // Ignore restricted/unsupported browser targets.
    }
}

/// Owns the browser `online`, `offline`, and optional `navigator.connection` `change` listeners
/// for one running web app or island. Dropping detaches all listeners cleanly.
pub(super) struct Guard {
    window: Option<JsValue>,
    connection: Option<JsValue>,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    listener: Closure<dyn FnMut()>,
}

#[inline(never)]
fn on_network_change(running: &Weak<RefCell<Option<super::Running>>>, wake: &dyn Fn()) {
    if super::panic_hook::is_panicked() {
        return;
    }
    let status = current_status();
    let Some(cell) = running.upgrade() else {
        return;
    };
    let _web_turn = rune_window::platform::web::enter_web_external_turn();
    let Ok(mut guard) = cell.try_borrow_mut() else {
        return;
    };
    let Some(r) = guard.as_mut() else {
        return;
    };
    let _island = r.panic_target.enter();
    let _phase = super::panic_hook::enter_phase(crate::PanicPhase::Handler);
    if r.app.set_network_status(status) && r.app.rt().stale() {
        r.frame_touch.mark_full();
        drop(_phase);
        drop(_island);
        drop(guard);
        wake();
    }
}

impl Guard {
    #[inline]
    pub(super) fn install(
        running: Weak<RefCell<Option<super::Running>>>,
        wake: impl Fn() + 'static,
    ) -> Self {
        let listener = Closure::<dyn FnMut()>::new(move || on_network_change(&running, &wake));
        Self::install_closure(listener)
    }

    #[inline(never)]
    fn install_closure(listener: Closure<dyn FnMut()>) -> Self {
        let window = web_sys::window().map(JsValue::from);
        let connection = window.as_ref().and_then(|win| {
            let nav = js_sys::Reflect::get(win, &"navigator".into()).ok()?;
            let conn = js_sys::Reflect::get(&nav, &"connection".into()).ok()?;
            (!conn.is_undefined() && !conn.is_null()).then_some(conn)
        });

        let handler = listener.as_ref();
        if let Some(win) = &window {
            call_event_listener(win, "addEventListener", "online", handler);
            call_event_listener(win, "addEventListener", "offline", handler);
        }
        if let Some(conn) = &connection {
            call_event_listener(conn, "addEventListener", "change", handler);
        }

        let cleanup_win = window.clone();
        let cleanup_conn = connection.clone();
        let cleanup_handler = handler.clone();
        let _panic_cleanup = super::panic_hook::register_cleanup(move || {
            if let Some(win) = &cleanup_win {
                call_event_listener(win, "removeEventListener", "online", &cleanup_handler);
                call_event_listener(win, "removeEventListener", "offline", &cleanup_handler);
            }
            if let Some(conn) = &cleanup_conn {
                call_event_listener(conn, "removeEventListener", "change", &cleanup_handler);
            }
        });

        Self {
            window,
            connection,
            _panic_cleanup,
            listener,
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let handler = self.listener.as_ref();
        if let Some(win) = &self.window {
            call_event_listener(win, "removeEventListener", "online", handler);
            call_event_listener(win, "removeEventListener", "offline", handler);
        }
        if let Some(conn) = &self.connection {
            call_event_listener(conn, "removeEventListener", "change", handler);
        }
    }
}
