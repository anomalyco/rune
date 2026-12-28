//! Web (`wasm32`) [`PlatformWindow`] implementation backed by an `HtmlCanvasElement`.
//!
//! DOM handles live in a main-thread `thread_local!` registry keyed by [`WindowId`] so
//! [`WebWindow`] itself (`{ id, raw_handle_id }`) is `Send + Sync` with zero `unsafe` code,
//! matching `Window: Send + Sync` across native and Web targets.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use raw_window_handle::{
    DisplayHandle, HandleError, RawDisplayHandle, RawWindowHandle, WebDisplayHandle,
    WebWindowHandle, WindowHandle,
};
use web_sys::{HtmlCanvasElement, Window};

use crate::backend::WindowBackend;
use crate::cursor::Cursor;
use crate::dpi::{LogicalSize, PhysicalPosition, PhysicalSize, Position, Size};
use crate::event_loop::{ExternalError, NotSupportedError};
use crate::monitor::{MonitorHandle, MonitorInfo, MonitorNativeId};
use crate::platform::web::WebCanvasHandle;
use crate::window::{CursorGrabMode, Fullscreen, Theme, WindowButtons, WindowId, WindowLevel};

use super::canvas::CanvasState;
use super::{is_dark_mode, scale_factor};

struct WebWindowInner {
    window: Window,
    raw: HtmlCanvasElement,
    canvas: Rc<RefCell<CanvasState>>,
    destroy_fn: Cell<Option<Box<dyn FnOnce()>>>,
}

thread_local! {
    static WINDOW_REGISTRY: RefCell<Vec<(WindowId, Rc<WebWindowInner>)>> =
        const { RefCell::new(Vec::new()) };
}

/// Live browser canvas window implementing [`PlatformWindow`].
pub struct WebWindow {
    id: WindowId,
    raw_handle_id: u32,
}

impl WebWindow {
    pub(crate) fn new(
        id: WindowId,
        raw_handle_id: u32,
        window: Window,
        raw: HtmlCanvasElement,
        canvas: Rc<RefCell<CanvasState>>,
        destroy_fn: Box<dyn FnOnce()>,
    ) -> Self {
        let inner = Rc::new(WebWindowInner {
            window,
            raw,
            canvas,
            destroy_fn: Cell::new(Some(destroy_fn)),
        });
        WINDOW_REGISTRY.with(|reg| reg.borrow_mut().push((id, inner)));
        Self { id, raw_handle_id }
    }

    fn inner(&self) -> Option<Rc<WebWindowInner>> {
        WINDOW_REGISTRY.with(|reg| {
            reg.borrow()
                .iter()
                .find(|(id, _)| *id == self.id)
                .map(|(_, inner)| Rc::clone(inner))
        })
    }
}

impl Drop for WebWindow {
    fn drop(&mut self) {
        let entry = WINDOW_REGISTRY
            .try_with(|reg| {
                let mut reg = reg.try_borrow_mut().ok()?;
                let pos = reg.iter().position(|(id, _)| *id == self.id)?;
                Some(reg.swap_remove(pos).1)
            })
            .ok()
            .flatten();
        if let Some(inner) = entry {
            if let Ok(mut canvas) = inner.canvas.try_borrow_mut() {
                canvas.remove_listeners();
            }
            if let Some(destroy_fn) = inner.destroy_fn.take() {
                destroy_fn();
            }
        }
    }
}

impl WindowBackend for WebWindow {
    #[allow(unsafe_code)]
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let raw = RawWindowHandle::Web(WebWindowHandle::new(self.raw_handle_id));
        // SAFETY: `self` owns the live `HtmlCanvasElement` carrying
        // `data-raw-handle="<self.raw_handle_id>"` for at least the lifetime of `&self`.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }

    #[allow(unsafe_code)]
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let raw = RawDisplayHandle::Web(WebDisplayHandle::new());
        // SAFETY: `WebDisplayHandle` carries no raw pointer and borrows `&self`.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
    fn id(&self) -> WindowId { self.id }

    fn scale_factor(&self) -> f64 {
        self.inner().map_or(1.0, |i| scale_factor(&i.window))
    }

    fn request_redraw(&self) {
        if let Some(i) = self.inner() {
            i.canvas.borrow().request_redraw();
        }
    }

    fn inner_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        self.outer_position()
    }

    fn outer_position(&self) -> Result<PhysicalPosition<i32>, NotSupportedError> {
        let Some(i) = self.inner() else {
            return Err(NotSupportedError::new());
        };
        let pos = i.canvas.borrow().position();
        Ok(pos.to_physical(scale_factor(&i.window)))
    }

    fn set_outer_position(&self, position: Position) {
        if let Some(i) = self.inner() {
            let logical = position.to_logical(scale_factor(&i.window));
            i.canvas.borrow().set_position(logical);
        }
    }

    fn inner_size(&self) -> PhysicalSize<u32> {
        self.inner().map_or_else(|| PhysicalSize::new(0, 0), |i| i.canvas.borrow().current_size.get())
    }

    fn request_inner_size(&self, size: Size) -> Option<PhysicalSize<u32>> {
        if let Some(i) = self.inner() {
            let logical = size.to_logical::<f64>(scale_factor(&i.window));
            let observer = i.canvas.borrow().apply_css_size(logical);
            if let Some(obs) = observer {
                obs.notify_resize();
            }
        }
        None
    }

    fn outer_size(&self) -> PhysicalSize<u32> {
        let Some(i) = self.inner() else {
            return PhysicalSize::new(0, 0);
        };
        let rect = i.raw.get_bounding_client_rect();
        LogicalSize::new(rect.width().max(0.0), rect.height().max(0.0))
            .to_physical(scale_factor(&i.window))
    }

    fn set_min_inner_size(&self, min_size: Option<Size>) {
        if let Some(i) = self.inner() {
            let scale = scale_factor(&i.window);
            i.canvas.borrow().set_min_size(min_size.map(|s| s.to_logical(scale)));
        }
    }

    fn set_max_inner_size(&self, max_size: Option<Size>) {
        if let Some(i) = self.inner() {
            let scale = scale_factor(&i.window);
            i.canvas.borrow().set_max_size(max_size.map(|s| s.to_logical(scale)));
        }
    }

    fn set_title(&self, title: &str) {
        if let Some(i) = self.inner() {
            i.raw.set_attribute("alt", title).ok();
        }
    }

    fn title(&self) -> String {
        self.inner().and_then(|i| i.raw.get_attribute("alt")).unwrap_or_default()
    }

    fn set_transparent(&self, _transparent: bool) {}
    fn set_visible(&self, _visible: bool) {}
    fn is_visible(&self) -> Option<bool> { None }
    fn set_resizable(&self, _resizable: bool) {}
    fn is_resizable(&self) -> bool { true }
    fn set_enabled_buttons(&self, _buttons: WindowButtons) {}
    fn enabled_buttons(&self) -> WindowButtons { WindowButtons::all() }
    fn set_minimized(&self, _minimized: bool) {}
    fn is_minimized(&self) -> Option<bool> { None }
    fn set_maximized(&self, _maximized: bool) {}
    fn is_maximized(&self) -> bool { false }

    fn set_fullscreen(&self, fullscreen: Option<Fullscreen>) {
        let Some(i) = self.inner() else { return };
        if fullscreen.is_some() {
            i.raw.request_fullscreen().ok();
        } else {
            let doc = {
                let canvas = i.canvas.borrow();
                canvas.is_fullscreen().then(|| canvas.document.clone())
            };
            if let Some(document) = doc {
                document.exit_fullscreen();
            }
        }
    }

    fn fullscreen(&self) -> Option<Fullscreen> {
        let i = self.inner()?;
        let is_fs = i.canvas.borrow().is_fullscreen();
        is_fs.then_some(Fullscreen::Borderless(None))
    }

    fn set_decorations(&self, _decorations: bool) {}
    fn is_decorated(&self) -> bool { false }
    fn set_window_level(&self, _level: WindowLevel) {}
    fn set_ime_cursor_area(&self, _position: Position, _size: Size) {}
    fn set_ime_allowed(&self, _allowed: bool) {}

    fn focus_window(&self) {
        if let Some(i) = self.inner() {
            i.window.focus().ok();
            i.raw.focus().ok();
        }
    }

    fn has_focus(&self) -> bool {
        self.inner().is_some_and(|i| i.canvas.borrow().has_focus.get())
    }

    fn theme(&self) -> Option<Theme> {
        self.inner()
            .and_then(|i| is_dark_mode(&i.window))
            .map(|dark| if dark { Theme::Dark } else { Theme::Light })
    }

    fn set_cursor(&self, cursor: Cursor) {
        if let Some(i) = self.inner() {
            i.canvas.borrow_mut().cursor.set_cursor(cursor);
        }
    }

    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), ExternalError> {
        let Some(i) = self.inner() else {
            return Err(ExternalError::Ignored);
        };
        match mode {
            CursorGrabMode::Locked => {
                i.raw.request_pointer_lock();
                Ok(())
            }
            CursorGrabMode::None => {
                let doc = i.canvas.borrow().document.clone();
                doc.exit_pointer_lock();
                Ok(())
            }
            CursorGrabMode::Confined => Err(ExternalError::NotSupported(
                NotSupportedError::with_reason("CursorGrabMode::Confined is not supported on Web"),
            )),
        }
    }

    fn set_cursor_visible(&self, visible: bool) {
        if let Some(i) = self.inner() {
            i.canvas.borrow_mut().cursor.set_visible(visible);
        }
    }

    fn current_monitor(&self) -> Option<MonitorHandle> {
        self.inner().and_then(|i| web_monitor_handle(&i.window))
    }

    fn available_monitors(&self) -> Vec<MonitorHandle> {
        self.current_monitor().into_iter().collect()
    }

    fn primary_monitor(&self) -> Option<MonitorHandle> {
        self.current_monitor()
    }
}

impl WebWindow {
    pub(crate) fn web_canvas(&self) -> Option<WebCanvasHandle> {
        self.inner().map(|i| WebCanvasHandle::new(i.raw.clone()))
    }

    pub(crate) fn web_canvas_id(&self) -> Option<String> {
        let id = self.inner()?.raw.id();
        (!id.is_empty()).then_some(id)
    }

    pub(crate) fn web_prevent_default(&self) -> bool {
        self.inner().is_none_or(|i| i.canvas.borrow().prevent_default.get())
    }

    pub(crate) fn web_set_prevent_default(&self, prevent_default: bool) {
        if let Some(i) = self.inner() {
            let canvas = &mut *i.canvas.borrow_mut();
            canvas.prevent_default.set(prevent_default);
            canvas.listeners.sync_prevent_default(&canvas.raw, prevent_default);
        }
    }

    pub(crate) fn web_reset_cached_size(&self) {
        if let Some(i) = self.inner() {
            let observer = {
                let canvas = i.canvas.borrow();
                canvas.old_size.set(PhysicalSize::new(0, 0));
                canvas.current_size.set(PhysicalSize::new(0, 0));
                canvas.resize_scale.clone()
            };
            if let Some(obs) = observer {
                obs.reobserve();
            }
        }
    }

    pub(crate) fn web_set_owned_focus_target(
        &self,
        predicate: Option<Box<dyn Fn(&web_sys::EventTarget) -> bool>>,
    ) {
        if let Some(i) = self.inner()
            && let Ok(canvas) = i.canvas.try_borrow()
            && let Ok(mut slot) = canvas.owned_focus_target.try_borrow_mut()
        {
            *slot = predicate.map(Rc::from);
        }
    }
}

/// Builds a [`MonitorHandle`] from `window.screen` and `devicePixelRatio`.
pub(crate) fn web_monitor_handle(window: &Window) -> Option<MonitorHandle> {
    let screen = window.screen().ok()?;
    let scale = scale_factor(window);
    let width = (f64::from(screen.width().ok()?.max(0)) * scale).round() as u32;
    let height = (f64::from(screen.height().ok()?.max(0)) * scale).round() as u32;
    Some(MonitorHandle::new(MonitorInfo {
        name: None,
        size: PhysicalSize::new(width, height),
        position: PhysicalPosition::new(0, 0),
        scale_factor: scale,
        refresh_rate_millihertz: None,
        native_id: MonitorNativeId::Web(0),
        video_modes: Vec::new(),
    }))
}