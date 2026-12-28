//! Same-origin browser popup window (`window.open`) host and per-document visibility/focus scope
//! for shared-state windows (`Tx::open_shared_window`) and foreign-document islands.

use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};

use rune_window::event_loop::{ActiveEventLoop, EventLoopProxy};
use rune_window::platform::web::WindowExtWebSys;
use rune_window::window::Window;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

use crate::app::{IslandControl, WindowRequest};
use crate::platform::target_hooks::web::app::QueuedWebPopup;
use crate::platform::web::app::WebAppExt as _;
use crate::window::WakeEvent;

use super::super::{Browser, Running, Wake, error, input, panic_hook, platform, web_math};
use super::{IslandManager, PendingIsland};

/// Per-`Running` document scope. For canvases living in the opener's `document`, `doc` and
/// `visible` are `None` so visibility continues to follow `SharedCore::is_visible()`. For canvases
/// in a foreign same-origin document (such as a `window.open` popup), `doc` and `visible` isolate
/// focus, title, DPR, viewport globals, and visibility from the opener tab.
#[derive(Default)]
pub(in crate::platform::web) struct DocScope {
    pub(in crate::platform::web) doc: Option<web_sys::Document>,
    pub(in crate::platform::web) visible: Option<bool>,
    pub(in crate::platform::web) popup_js: Option<JsValue>,
    pub(in crate::platform::web) pending_focus: Option<(NonZeroU64, String)>,
}

impl DocScope {
    /// Builds a `DocScope` for `canvas`, isolating it when its `ownerDocument` differs from the
    /// opener's `document` (or when `popup_js` is provided).
    pub(in crate::platform::web) fn for_canvas(
        canvas: &web_sys::HtmlCanvasElement,
        doc_visible: bool,
        popup_js: Option<JsValue>,
    ) -> Self {
        let owner = canvas.owner_document();
        let opener = web_sys::window().and_then(|w| w.document());
        let foreign = popup_js.is_some()
            || match (&owner, &opener) {
                (Some(a), Some(b)) => a != b,
                _ => false,
            };
        if foreign {
            Self {
                doc: owner,
                visible: Some(doc_visible),
                popup_js,
                pending_focus: None,
            }
        } else {
            Self::default()
        }
    }

    #[inline]
    pub(in crate::platform::web) fn is_foreign(&self) -> bool {
        self.visible.is_some()
    }

    pub(in crate::platform::web) fn record_focus(&mut self, req: Option<(NonZeroU64, String)>) {
        if let Some((ord, key)) = req
            && self.pending_focus.as_ref().is_none_or(|(prev, _)| ord >= *prev)
        {
            self.pending_focus = Some((ord, key));
        }
    }

    pub(in crate::platform::web) fn take_focus(&mut self) -> Option<(NonZeroU64, String)> {
        self.pending_focus.take()
    }
}

/// Returns `(owner_window, owner_document)` for `canvas`, falling back to the opener's globals.
pub(in crate::platform::web) fn canvas_realm(
    canvas: Option<&web_sys::HtmlCanvasElement>,
) -> (Option<web_sys::Window>, Option<web_sys::Document>) {
    if let Some(doc) = canvas.and_then(|c| c.owner_document()) {
        let win = doc.default_view().or_else(web_sys::window);
        return (win, Some(doc));
    }
    let win = web_sys::window();
    let doc = win.as_ref().and_then(web_sys::Window::document);
    (win, doc)
}

/// Reads the opener screen's usable work area `(left, top, width, height)` in CSS pixels.
pub(super) fn read_screen_work_area() -> Option<(f64, f64, f64, f64)> {
    let arr = platform::screen_work_area()?;
    Some((
        arr.get(0).as_f64()?,
        arr.get(1).as_f64()?,
        arr.get(2).as_f64()?,
        arr.get(3).as_f64()?,
    ))
}

/// Applies a `Tx` `FrameRequest` to a popup browser window when `popup_js` is present, or updates
/// `canvas.style.height` for an inline/main canvas.
pub(in crate::platform::web) fn apply_window_frame(
    popup_js: Option<&JsValue>,
    req: crate::window::frame::FrameRequest,
    window: &Window,
) {
    if let Some(js) = popup_js {
        if let Some((w, h)) = req.size {
            platform::resize_popup(js, f64::from(w), f64::from(h));
        }
        if req.center
            && let Some((al, at, aw, ah)) = read_screen_work_area()
            && let Some(bounds) = read_popup_bounds(js)
        {
            let cx = al + ((aw - bounds[4]) * 0.5).max(0.0);
            let cy = at + ((ah - bounds[5]) * 0.5).max(0.0);
            platform::move_popup(js, cx, cy);
        }
        return;
    }
    if let Some((_, h)) = req.size
        && let Some(canvas) = window.html_canvas()
    {
        canvas
            .style()
            .set_property("height", super::super::page::fmt_px(h).as_str())
            .ok();
    }
}

fn read_popup_bounds(js: &JsValue) -> Option<[f64; 6]> {
    let arr = platform::popup_bounds(js)?;
    Some([
        arr.get(0).as_f64()?,
        arr.get(1).as_f64()?,
        arr.get(2).as_f64()?,
        arr.get(3).as_f64()?,
        arr.get(4).as_f64()?,
        arr.get(5).as_f64()?,
    ])
}

impl Running {
    #[inline]
    pub(in crate::platform::web) fn is_doc_visible(&self) -> bool {
        self.doc_scope.visible.unwrap_or_else(|| self.shared.is_visible())
    }

    #[inline]
    pub(in crate::platform::web) fn is_doc_hidden(&self) -> bool {
        !self.is_doc_visible()
    }

    #[inline]
    pub(in crate::platform::web) fn owner_document(&self) -> Option<web_sys::Document> {
        self.doc_scope
            .doc
            .clone()
            .or_else(|| web_sys::window().and_then(|w| w.document()))
    }

    #[inline]
    pub(in crate::platform::web) fn owner_window(&self) -> Option<web_sys::Window> {
        self.doc_scope
            .doc
            .as_ref()
            .and_then(web_sys::Document::default_view)
            .or_else(web_sys::window)
    }

    /// Takes the latest `Tx::focus_window` request recorded on this runtime or forwarded from
    /// `drain_in_canvas` when it did not match an in-canvas window.
    pub(in crate::platform::web) fn take_external_focus_request(
        &mut self,
    ) -> Option<(NonZeroU64, String)> {
        let mut latest = self.doc_scope.take_focus();
        if let Some((ord, key)) = self.app.rt_mut().host.pending_focus_window.take()
            && latest.as_ref().is_none_or(|(prev, _)| ord >= *prev)
        {
            latest = Some((ord, key));
        }
        latest
    }
}

/// Live owner of a `window.open` popup hosting a `SharedWindowSpec<S>`.
pub(super) struct PopupHost {
    pub(super) key: String,
    pub(super) js: JsValue,
    pub(super) handle: crate::WindowHandle,
    events: Arc<Mutex<Vec<WakeEvent>>>,
    on_open_failed: Option<Box<dyn FnOnce(&str)>>,
    on_close_before_start: Option<Box<dyn FnOnce()>>,
    failure: Option<String>,
    _on_close: Closure<dyn FnMut()>,
    _panic_cleanup: panic_hook::CleanupGuard,
}

impl PopupHost {
    /// Opens a browser popup window synchronously via `window.open` and returns its host and
    /// newly created full-viewport `<canvas>`. On failure, marks `spec.handle` closed and fires
    /// `spec.on_open_failed`.
    pub(super) fn open(
        mut spec: QueuedWebPopup,
        size: (f32, f32),
        control: Arc<IslandControl>,
        proxy: &EventLoopProxy<Wake>,
    ) -> Result<(Self, web_sys::HtmlCanvasElement), String> {
        let work_area = read_screen_work_area();
        let geom = web_math::popup::resolve_popup_geometry(
            size,
            spec.position,
            spec.centered,
            spec.resizable,
            work_area,
        );
        let features = web_math::popup::format_popup_features(&geom);
        let close_control = Arc::clone(&control);
        let close_proxy = proxy.clone();
        let on_close = Closure::<dyn FnMut()>::new(move || {
            if panic_hook::is_panicked() {
                return;
            }
            crate::app::IslandHandle { inner: Arc::clone(&close_control) }.unmount();
            close_proxy.send_event(Wake::Islands).ok();
        });
        let js = platform::open_popup_window(
            &spec.title,
            &features,
            spec.open_inactive,
            on_close.as_ref().unchecked_ref(),
        );
        if let Some(err) = platform::popup_error(&js) {
            spec.fail(&err);
            return Err(err);
        }
        let canvas_val = platform::popup_canvas(&js);
        if canvas_val.is_null() || canvas_val.is_undefined() {
            platform::close_popup(&js);
            let err = "popup canvas is unavailable".to_owned();
            spec.fail(&err);
            return Err(err);
        }
        // Cross-realm `HTMLCanvasElement` created by `popup.document.createElement('canvas')`;
        // avoid `dyn_into` because `instanceof` checks the opener realm's constructor.
        let canvas: web_sys::HtmlCanvasElement = canvas_val.unchecked_into();
        let cleanup_js = js.clone();
        let _panic_cleanup = panic_hook::register_cleanup(move || {
            platform::close_popup(&cleanup_js);
        });
        let events: Arc<Mutex<Vec<WakeEvent>>> = Arc::default();
        let cb_events = Arc::clone(&events);
        let cb_proxy = proxy.clone();
        spec.handle.bind_callback(
            Arc::new(move |ev| {
                crate::sync::lock_unpoisoned(&cb_events).push(ev);
                cb_proxy.send_event(Wake::Islands).ok();
            }),
            0,
        );
        spec.handle.set_shown(true);
        if let Some(on_created) = spec.on_created.take() {
            on_created(spec.handle.clone());
        }
        let host = Self {
            key: spec.key,
            js,
            handle: spec.handle,
            events,
            on_open_failed: spec.on_open_failed.take(),
            on_close_before_start: spec.on_close_before_start.take(),
            failure: None,
            _on_close: on_close,
            _panic_cleanup,
        };
        host.sync_placement(1.0);
        Ok((host, canvas))
    }

    /// Clears pre-start failure/close hooks once `Running` is mounted (after which
    /// `SharedIslandRuntime::run_on_close` owns `on_close`).
    pub(super) fn mark_started(&mut self, scale: f64) {
        self.on_open_failed = None;
        self.on_close_before_start = None;
        self.sync_placement(scale);
    }

    /// Records a startup failure (such as GPU/CPU init failure) so `close` invokes
    /// `on_open_failed` instead of `on_close`.
    pub(super) fn note_open_failed(&mut self, reason: &str) {
        if self.failure.is_none() {
            self.failure = Some(reason.to_owned());
        }
    }

    pub(super) fn is_closed(&self) -> bool {
        platform::is_popup_closed(&self.js)
    }

    pub(super) fn focus(&self) {
        platform::focus_popup(&self.js);
    }

    pub(super) fn sync_placement(&self, scale: f64) {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        self.handle.set_non_winit_scale(Some(scale));
        if let Some(bounds) = read_popup_bounds(&self.js) {
            let (placement, outer) = web_math::popup::placement_from_popup_bounds(
                bounds,
                scale,
                read_screen_work_area(),
            );
            self.handle.set_non_winit_placement(Some(placement), Some(outer));
        }
    }

    /// Drains `WindowHandle` requests queued for this popup. Returns `true` when closing.
    pub(super) fn drain_handle_events(
        &self,
        window: &Window,
        mut running: Option<&mut Running>,
    ) -> bool {
        let batch = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.events));
        if batch.is_empty() {
            return false;
        }
        let scale = window.scale_factor().max(1e-3);
        let mut moved = false;
        for ev in batch {
            match ev {
                WakeEvent::Window(_, WindowRequest::Close) => return true,
                WakeEvent::Window(_, WindowRequest::Open(_) | WindowRequest::Show)
                | WakeEvent::Focus(_) => {
                    self.focus();
                    window.focus_window();
                }
                WakeEvent::LogicalPosition(_, (x, y)) => {
                    platform::move_popup(&self.js, x, y);
                    moved = true;
                }
                WakeEvent::Position(_, (x, y)) => {
                    platform::move_popup(&self.js, f64::from(x) / scale, f64::from(y) / scale);
                    moved = true;
                }
                WakeEvent::OuterFrame(_, (x, y), (w, h)) => {
                    platform::move_popup(&self.js, x, y);
                    platform::resize_popup(&self.js, f64::from(w), f64::from(h));
                    moved = true;
                }
                WakeEvent::Frame(_, req) => {
                    apply_window_frame(Some(&self.js), req, window);
                    moved = true;
                }
                WakeEvent::KeepAwake(_, on) => {
                    if let Some(r) = running.as_deref_mut() {
                        input::sync_keep_awake(&r.input.handle, on);
                    }
                }
                WakeEvent::InhibitShortcuts(_, on) => {
                    if let Some(r) = running.as_deref_mut() {
                        input::sync_inhibit_shortcuts(&r.input.handle, on);
                    }
                }
                _ => {}
            }
        }
        if moved {
            self.sync_placement(scale);
        }
        false
    }

    pub(super) fn close(mut self, was_running: bool) {
        let failure = self.failure.take();
        self.handle.set_non_winit_placement(None, None);
        self.handle.set_non_winit_scale(None);
        self.handle.mark_closed(failure.clone());
        if let Some(reason) = failure {
            if let Some(cb) = self.on_open_failed.take() {
                cb(&reason);
            }
        } else if !was_running
            && let Some(cb) = self.on_close_before_start.take()
        {
            cb();
        }
        platform::close_popup(&self.js);
    }
}

impl IslandManager {
    /// Validates and opens a queued popup window, returning `(PopupHost, canvas)` or reporting the
    /// failure to `popup.handle` / `on_open_failed` and `control`.
    pub(super) fn open_pending_popup(
        &self,
        pending: &mut PendingIsland,
        popup: QueuedWebPopup,
        proxy: &EventLoopProxy<Wake>,
    ) -> Option<(PopupHost, web_sys::HtmlCanvasElement)> {
        let primary_key = self.primary_window_key.as_deref();
        let open_keys = self
            .slots
            .iter()
            .filter_map(|s| s.popup.as_ref().map(|p| p.key.as_str()));
        if let Err(err) = web_math::popup::validate_shared_window_key(&popup.key, primary_key, open_keys) {
            pending.control.fail(err.clone());
            popup.fail(&err);
            return None;
        }
        match PopupHost::open(popup, pending.size, Arc::clone(&pending.control), proxy) {
            Ok(opened) => Some(opened),
            Err(err) => {
                pending.control.fail(err);
                None
            }
        }
    }

    /// Focuses an open popup window matching `key`, returning `true` when found.
    pub(super) fn focus_popup_by_key(&self, key: &str) -> bool {
        let Some(slot) = self
            .slots
            .iter()
            .find(|s| s.popup.as_ref().is_some_and(|p| p.key == key && !p.is_closed()))
        else {
            return false;
        };
        if let Some(popup) = &slot.popup {
            popup.focus();
        }
        slot.window.focus_window();
        true
    }

    /// Collects newly queued islands/shared windows and the latest `Tx::focus_window` request from
    /// all currently mounted islands (without blocking on an already-borrowed `Running`).
    pub(super) fn collect_pending_windows_and_focus(
        &self,
        queued_out: &mut Vec<PendingIsland>,
        latest_focus: &mut Option<(NonZeroU64, String)>,
    ) {
        for slot in &self.slots {
            let Ok(mut running) = slot.running.try_borrow_mut() else {
                continue;
            };
            let Some(r) = &mut *running else {
                continue;
            };
            queued_out.extend(r.app.take_queued_web_islands());
            if let Some((ord, key)) = r.take_external_focus_request()
                && latest_focus.as_ref().is_none_or(|(prev, _)| ord >= *prev)
            {
                *latest_focus = Some((ord, key));
            }
        }
    }

    /// Unmounts any not-yet-started shared-state slots (such as a popup still awaiting GPU init)
    /// belonging to `shared` when its owning primary app retires.
    pub(in crate::platform::web) fn unmount_pending_for_shared(
        &mut self,
        shared: &Arc<crate::app::SharedCore>,
    ) {
        let ids: Vec<u64> = self
            .slots
            .iter()
            .filter(|s| !s.independent_shared && Arc::ptr_eq(&s.shared, shared))
            .map(|s| s.id)
            .collect();
        for id in ids {
            self.unmount_island(id);
        }
    }
}

impl Browser {
    /// Synchronously drains queued `WebIsland` and `Tx::open_shared_window` requests (so
    /// `window.open` executes inside the active DOM user-gesture turn) and applies the latest
    /// `Tx::focus_window` request targeting the primary window or an open popup window.
    pub(in crate::platform::web) fn drain_shared_windows_and_focus(
        &mut self,
        event_loop: &ActiveEventLoop,
    ) {
        let mut newly_queued = Vec::new();
        let mut latest_focus: Option<(NonZeroU64, String)> = None;
        let mut primary_key: Option<String> = None;
        if let Ok(mut running) = self.running.try_borrow_mut()
            && let Some(r) = &mut *running
        {
            primary_key = Some(r.window_key.clone());
            newly_queued.extend(r.app.take_queued_web_islands());
            // Let in-canvas windows handle their own keys first when any exist.
            if !r.in_canvas.manager.is_empty() && r.app.rt().host.pending_focus_window.is_some() {
                let _ = r.drain_in_canvas();
            }
            if let Some(req) = r.take_external_focus_request() {
                latest_focus = Some(req);
            }
        }
        self.islands
            .collect_pending_windows_and_focus(&mut newly_queued, &mut latest_focus);
        let had_new = !newly_queued.is_empty();
        for island in newly_queued {
            let is_popup = island.popup.is_some();
            if let Err(err) = self.islands.enqueue(island)
                && !is_popup
            {
                error(&err, None, true, false);
            }
        }
        if had_new || !self.islands.queued.borrow().is_empty() {
            self.islands
                .drain_queued(event_loop, &self.proxy, &mut self.shared_webgpu);
        }
        if let Some((_, key)) = latest_focus
            && !key.is_empty()
            && !self.islands.focus_popup_by_key(&key)
            && primary_key.as_deref() == Some(key.as_str())
            && let Some(window) = &self.window
        {
            window.focus_window();
        }
    }
}
