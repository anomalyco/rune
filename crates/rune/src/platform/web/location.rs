//! Browser history (`popstate` / `hashchange`) listener guard and URL synchronization for
//! [`Running`].

use std::{cell::RefCell, rc::Weak, sync::Arc};

use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use winit::window::Window;

use crate::platform::web_history::UrlSyncOutcome;

use super::{Draw, Running, page, platform};

/// Open an HTTP(S) or mail link in a new browser tab. Call from a user input handler;
/// browser popup policy applies. The new page receives no opener or referrer. An error when
/// no click or key press is active, as browsers block the tab then; a tab blocked otherwise
/// can't be seen, since the browser never hands back a tab opened without an opener.
pub fn open_url(url: &str) -> Result<(), String> {
    let url = crate::open_url::check(url).map_err(|e| e.to_string())?;
    match platform::open_link(&url) {
        Ok(true) => Ok(()),
        Ok(false) => Err("the browser blocks new tabs outside a click or key press".into()),
        Err(e) => Err(format!("{e:?}")),
    }
}

/// Open a link in this tab, as `Tx::open_url_same_tab` does: a link on the page's origin goes
/// to the app's `App::same_tab_router` first, and the browser loads it with `location.assign`
/// unless the router handled it. A link without a scheme (`/notes/42`) is relative to the page.
pub fn open_url_same_tab(url: &str) -> Result<(), String> {
    let url = crate::open_url::check_same_tab(url).map_err(|e| e.to_string())?;
    let resolved = platform::resolve_link(&url).map_err(|e| format!("{e:?}"))?;
    let href = resolved.get(0).as_string().unwrap_or_default();
    if resolved.get(1).is_truthy() && page::route(&href) {
        let synced = platform::sync_location();
        if !synced.is_empty() {
            page::sync_url(&synced);
        }
        return Ok(());
    }
    platform::assign_link(&href).map_err(|e| format!("{e:?}"))
}

/// The browser page's current URL (`window.location.href`), or `None` when unavailable.
///
/// Safe to call at startup (for example inside `App::init` for deep links) or outside a view.
/// Inside a view, prefer [`Cx::current_url`](crate::Cx::current_url), which stays synchronized
/// across `popstate`, `hashchange`, `Tx::push_url`, and `Tx::replace_url` and rebuilds views and
/// memos automatically.
pub fn current_url() -> Option<String> {
    let href = platform::current_url();
    (!href.is_empty()).then_some(href)
}

pub(crate) fn push_url_resolved(url: &str) -> Result<String, String> {
    let url = crate::open_url::check_history_url(url).map_err(|e| e.to_string())?;
    let href = platform::push_url(&url).map_err(|e| format!("{e:?}"))?;
    page::sync_url(&href);
    Ok(href)
}

pub(crate) fn replace_url_resolved(url: &str) -> Result<String, String> {
    let url = crate::open_url::check_history_url(url).map_err(|e| e.to_string())?;
    let href = platform::replace_url(&url).map_err(|e| format!("{e:?}"))?;
    page::sync_url(&href);
    Ok(href)
}

/// Pushes a same-origin URL onto browser history via `history.pushState` and synchronizes
/// [`Cx::current_url`](crate::Cx::current_url) without re-firing `App::on_url_change`.
/// Rejects malformed, non-HTTP(S), and cross-origin URLs cleanly (catching `SecurityError`).
pub fn push_url(url: &str) -> Result<(), String> {
    push_url_resolved(url).map(|_| ())
}

/// Replaces the current browser history entry with a same-origin URL via `history.replaceState`
/// and synchronizes [`Cx::current_url`](crate::Cx::current_url) without re-firing
/// `App::on_url_change`. Rejects malformed, non-HTTP(S), and cross-origin URLs cleanly (catching
/// `SecurityError`).
pub fn replace_url(url: &str) -> Result<(), String> {
    replace_url_resolved(url).map(|_| ())
}

/// Guard keeping `window` `popstate` and `hashchange` listeners and the host's programmatic URL
/// sync hook active while a web app or sibling island is running, removing all of them on drop.
pub(super) struct LocationWatch {
    dispose: js_sys::Function,
    _cb: Closure<dyn FnMut(String)>,
    sync_id: u64,
}

impl LocationWatch {
    pub(super) fn start(running: Weak<RefCell<Option<Running>>>, window: Arc<Window>) -> Self {
        let (cb_running, cb_window) = (running.clone(), window.clone());
        let cb = Closure::<dyn FnMut(String)>::new(move |href: String| {
            crate::platform::web_history::set_live_page_url(Some(&href));
            let Some(running) = cb_running.upgrade() else { return };
            let Ok(mut running) = running.try_borrow_mut() else {
                page::defer_url_sync(&href);
                return;
            };
            if let Some(r) = &mut *running && r.on_location_change(&href) {
                r.request_redraw(&cb_window);
            }
        });
        let dispose = platform::watch_location(cb.as_ref().unchecked_ref());
        let sync_id = page::register_url_sync(move |href| {
            let Some(rc) = running.upgrade() else {
                return UrlSyncOutcome::Gone;
            };
            let Ok(mut guard) = rc.try_borrow_mut() else {
                return UrlSyncOutcome::Deferred;
            };
            let Some(r) = &mut *guard else {
                return UrlSyncOutcome::Deferred;
            };
            if r.sync_programmatic_url(href) {
                r.request_redraw(&window);
            }
            UrlSyncOutcome::Synced
        });
        Self { dispose, _cb: cb, sync_id }
    }
}

impl Drop for LocationWatch {
    fn drop(&mut self) {
        page::unregister_url_sync(self.sync_id);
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
