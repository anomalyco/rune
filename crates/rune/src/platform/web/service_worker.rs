//! Browser Service Worker update lifecycle watcher and apply helper for [`Running`].

use std::{cell::RefCell, rc::Weak, sync::Arc};

use rune_window::window::Window;
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::*};

use crate::platform::web::app::WebAppExt as _;

use super::{Draw, Running};

#[wasm_bindgen(module = "/src/platform/web/service_worker.js")]
extern "C" {
    #[wasm_bindgen(js_name = watchServiceWorkerUpdate)]
    fn watch_service_worker_update(on_update: &js_sys::Function) -> js_sys::Function;
    #[wasm_bindgen(js_name = applyServiceWorkerUpdate)]
    fn apply_service_worker_update(message: &str) -> bool;
}

/// Guard keeping `ServiceWorkerRegistration` / installing-worker update listeners active while a
/// web app or island with `App::on_service_worker_update` is running, removing them on drop or
/// panic teardown.
pub(super) struct ServiceWorkerWatch {
    dispose: js_sys::Function,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    _cb: Closure<dyn FnMut()>,
}

impl ServiceWorkerWatch {
    pub(super) fn start(running: Weak<RefCell<Option<Running>>>, window: Arc<Window>) -> Self {
        let cb = Closure::<dyn FnMut()>::new(move || {
            if super::panic_hook::is_panicked() {
                return;
            }
            let Some(rc) = running.upgrade() else { return };
            let _web_turn = rune_window::platform::web::enter_web_external_turn();
            let Ok(mut guard) = rc.try_borrow_mut() else {
                return;
            };
            if let Some(r) = &mut *guard {
                let _island = r.panic_target.enter();
                let _phase = super::panic_hook::enter_phase(crate::PanicPhase::Handler);
                if r.on_service_worker_update() {
                    r.request_redraw(&window);
                }
            }
        });
        let dispose = watch_service_worker_update(cb.as_ref().unchecked_ref());
        let cleanup_dispose = dispose.clone();
        let _panic_cleanup = super::panic_hook::register_cleanup(move || {
            cleanup_dispose.call0(&JsValue::UNDEFINED).ok();
        });
        Self {
            dispose,
            _panic_cleanup,
            _cb: cb,
        }
    }
}

impl Drop for ServiceWorkerWatch {
    fn drop(&mut self) {
        self.dispose.call0(&JsValue::UNDEFINED).ok();
    }
}

impl Running {
    pub(super) fn on_service_worker_update(&mut self) -> bool {
        if matches!(self.draw, Draw::TerminalFailed) {
            return false;
        }
        if !self.app.apply_service_worker_update() {
            return false;
        }
        self.frame_touch.mark_full();
        true
    }
}

pub(crate) fn apply_update() -> bool {
    apply_service_worker_update("")
}

pub(crate) fn apply_update_with_message(message: &str) -> bool {
    apply_service_worker_update(message)
}
