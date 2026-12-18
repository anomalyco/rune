//! Browser history (`popstate` / `hashchange`) listener guard and URL synchronization for
//! [`Running`].

use crate::platform::web::app::WebAppExt as _;
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::Arc,
};

use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use rune_window::window::Window;

use crate::platform::web_history::UrlSyncOutcome;

use super::{Draw, Running, page, platform};

/// Guard keeping `window` `popstate` and `hashchange` listeners and the host's programmatic URL
/// sync hook active while a web app or sibling island is running, removing all of them on drop.
pub(super) struct LocationWatch {
    dispose: js_sys::Function,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    _cb: Closure<dyn FnMut(String, bool)>,
    sync_id: u64,
}

impl LocationWatch {
    pub(super) fn start(running: Weak<RefCell<Option<Running>>>, window: Arc<Window>) -> Self {
        let (cb_running, cb_window) = (running.clone(), window.clone());
        let deferred_popstate = Rc::new(Cell::new(false));
        let cb_deferred_popstate = deferred_popstate.clone();
        let cb = Closure::<dyn FnMut(String, bool)>::new(move |href: String, is_popstate: bool| {
            if super::panic_hook::is_panicked() { return; }
            crate::platform::web_history::set_live_page_url(Some(&href));
            let Some(running) = cb_running.upgrade() else { return };
            let _web_turn = rune_window::platform::web::enter_web_external_turn();
            let Ok(mut running) = running.try_borrow_mut() else {
                if is_popstate && !href.is_empty() {
                    cb_deferred_popstate.set(true);
                }
                page::defer_url_sync(&href, is_popstate);
                return;
            };
            if let Some(r) = &mut *running {
                let _island = r.panic_target.enter();
                let _phase = super::panic_hook::enter_phase(crate::PanicPhase::Handler);
                if r.on_location_change(&href, is_popstate) {
                    r.request_redraw(&cb_window);
                }
            }
        });
        let dispose = platform::watch_location(cb.as_ref().unchecked_ref());
        let sync_id = page::register_url_sync(move |href, is_popstate| {
            if super::panic_hook::is_panicked() {
                return UrlSyncOutcome::Gone;
            }
            let Some(rc) = running.upgrade() else {
                return UrlSyncOutcome::Gone;
            };
            let _web_turn = rune_window::platform::web::enter_web_external_turn();
            let Ok(mut guard) = rc.try_borrow_mut() else {
                return UrlSyncOutcome::Deferred;
            };
            let Some(r) = &mut *guard else {
                return UrlSyncOutcome::Deferred;
            };
            let _island = r.panic_target.enter();
            let deliver_popstate = is_popstate && deferred_popstate.replace(false);
            let phase = if deliver_popstate {
                crate::PanicPhase::Handler
            } else {
                crate::PanicPhase::Update
            };
            let _phase = super::panic_hook::enter_phase(phase);
            let redraw = if deliver_popstate {
                r.on_location_change(href, true)
            } else {
                r.sync_programmatic_url(href)
            };
            if redraw {
                r.request_redraw(&window);
            }
            UrlSyncOutcome::Synced
        });
        let cleanup_dispose = dispose.clone();
        let _panic_cleanup = super::panic_hook::register_cleanup(move || {
            page::unregister_url_sync(sync_id);
            cleanup_dispose.call0(&JsValue::UNDEFINED).ok();
        });
        Self { dispose, _panic_cleanup, _cb: cb, sync_id }
    }
}

impl Drop for LocationWatch {
    fn drop(&mut self) {
        page::unregister_url_sync(self.sync_id);
        self.dispose.call0(&JsValue::UNDEFINED).ok();
    }
}

impl Running {
    /// Applies a browser `popstate` / `hashchange` URL event, returning whether to request a frame.
    pub(super) fn on_location_change(&mut self, href: &str, is_popstate: bool) -> bool {
        if matches!(self.draw, Draw::TerminalFailed) {
            return false;
        }
        let handled = if is_popstate {
            self.app.apply_popstate(href)
        } else {
            self.app.apply_url_change(href)
        };
        if !handled {
            return false;
        }
        self.frame_touch.mark_full();
        true
    }

    /// Synchronizes `Cx::current_url` after a programmatic `rune::web::push_url` /
    /// `rune::web::replace_url`, returning whether to request a redraw.
    pub(super) fn sync_programmatic_url(&mut self, href: &str) -> bool {
        if matches!(self.draw, Draw::TerminalFailed) {
            return false;
        }
        let changed = self.app.rt_mut().sync_programmatic_url(href);
        let in_canvas_changed = self.in_canvas.manager.sync_programmatic_url(href);
        if !changed && !in_canvas_changed && !self.app.rt().needs_commit() {
            return false;
        }
        self.frame_touch.mark_full();
        true
    }
}
