//! Browser history (`popstate` / `hashchange`) listener guard and URL synchronization for
//! [`Running`].

use std::{cell::RefCell, rc::Weak, sync::Arc};

use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use winit::window::Window;

use super::{Draw, Running, platform};

/// Guard keeping `window` `popstate` and `hashchange` listeners active while a web app is running
/// and removing both listeners on teardown.
pub(super) struct LocationWatch {
    dispose: js_sys::Function,
    _cb: Closure<dyn FnMut(String)>,
}

impl LocationWatch {
    pub(super) fn start(running: Weak<RefCell<Option<Running>>>, window: Arc<Window>) -> Self {
        let cb = Closure::<dyn FnMut(String)>::new(move |href: String| {
            let Some(running) = running.upgrade() else { return };
            // Drop synchronous re-entrant notifications fired while Rust already holds `Running`.
            let Ok(mut running) = running.try_borrow_mut() else { return };
            if let Some(r) = &mut *running && r.on_location_change(&href) {
                window.request_redraw();
            }
        });
        let dispose = platform::watch_location(cb.as_ref().unchecked_ref());
        Self { dispose, _cb: cb }
    }
}

impl Drop for LocationWatch {
    fn drop(&mut self) {
        self.dispose.call0(&JsValue::UNDEFINED).ok();
    }
}

impl Running {
    /// Applies a browser `popstate` / `hashchange` URL change, returning whether to request a frame.
    pub(super) fn on_location_change(&mut self, href: &str) -> bool {
        if matches!(self.draw, Draw::TerminalFailed) {
            return false;
        }
        if !self.app.apply_url_change(href) {
            return false;
        }
        self.frame_touch.mark_full();
        true
    }

    /// Synchronizes `Cx::current_url` after a programmatic `rune::web::push_url` /
    /// `rune::web::replace_url` outside a frame, returning whether the cached URL changed.
    pub(super) fn sync_programmatic_url(&mut self, href: &str) -> bool {
        if matches!(self.draw, Draw::TerminalFailed) {
            return false;
        }
        let prev = self.app.rt().current_url();
        if prev == Some(href) {
            return false;
        }
        self.app.rt_mut().set_current_url(Some(href));
        self.frame_touch.mark_full();
        true
    }
}
