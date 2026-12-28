//! Canvas element adoption/creation, CSS geometry helpers, and panic-safe DOM listener handles.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use js_sys::Function;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::wasm_bindgen;
use web_sys::{CssStyleDeclaration, Document, EventTarget, HtmlCanvasElement, Window};

use crate::dpi::{LogicalPosition, LogicalSize, PhysicalSize};
use crate::event::{InnerSizeWriter, WindowEvent};
use crate::event_loop::OsError;
use crate::window::{WindowAttributes, WindowId};

use super::cursor::WebCursorHandler;
use super::detach::DetachGuard;
use super::input::CanvasInputListeners;
use super::observers::{IntersectionObserverHandle, MediaQueryListHandle, ResizeScaleObserver};
use super::scale_factor;
use super::schedule::AnimationFrameRequest;

/// RAII DOM event listener registered in [`DetachGuard`] so fatal panic teardown disconnects it
/// without borrowing any `CanvasState` or `Runner` `RefCell`.
pub(crate) struct EventListenerHandle<T: ?Sized> {
    target: EventTarget,
    event_type: &'static str,
    _detach: DetachGuard,
    closure: Closure<T>,
}

#[wasm_bindgen(
    inline_js = "const PASSIVE = { passive: true }; export function add_passive_listener(t, e, f) { try { t.addEventListener(e, f, PASSIVE); } catch {} }"
)]
extern "C" {
    fn add_passive_listener(target: &EventTarget, event_type: &str, listener: &Function);
}

impl<T: ?Sized> EventListenerHandle<T> {
    pub(crate) fn new<U: Into<EventTarget>>(
        target: U,
        event_type: &'static str,
        closure: Closure<T>,
    ) -> Self {
        Self::register(target, event_type, closure, false)
    }

    pub(crate) fn new_passive<U: Into<EventTarget>>(
        target: U,
        event_type: &'static str,
        closure: Closure<T>,
    ) -> Self {
        Self::register(target, event_type, closure, true)
    }

    fn register<U: Into<EventTarget>>(
        target: U,
        event_type: &'static str,
        closure: Closure<T>,
        passive: bool,
    ) -> Self {
        let target = target.into();
        let listener_fn: &Function = closure.as_ref().unchecked_ref();
        if passive {
            add_passive_listener(&target, event_type, listener_fn);
        } else {
            target.add_event_listener_with_callback(event_type, listener_fn).ok();
        }
        let detach_target = target.clone();
        let detach_fn = listener_fn.clone();
        let _detach = DetachGuard::new(move || {
            detach_target.remove_event_listener_with_callback(event_type, &detach_fn).ok();
        });
        Self { target, event_type, _detach, closure }
    }
}

impl<T: ?Sized> Drop for EventListenerHandle<T> {
    fn drop(&mut self) {
        self.target
            .remove_event_listener_with_callback(self.event_type, self.closure.as_ref().unchecked_ref())
            .ok();
    }
}

/// Pair of computed (`getComputedStyle`) and inline (`element.style`) CSS declarations.
#[derive(Clone)]
pub(crate) struct CanvasStyle {
    computed: Option<CssStyleDeclaration>,
    inline: CssStyleDeclaration,
}

impl CanvasStyle {
    pub(crate) fn new(window: &Window, canvas: &HtmlCanvasElement) -> Self {
        let computed = window.get_computed_style(canvas).ok().flatten();
        let inline = canvas.style();
        Self { computed, inline }
    }

    pub(crate) fn get(&self, property: &str) -> String {
        self.computed
            .as_ref()
            .and_then(|s| s.get_property_value(property).ok())
            .unwrap_or_default()
    }

    pub(crate) fn set(&self, property: &str, value: &str) {
        self.inline.set_property(property, value).ok();
    }

    pub(crate) fn remove(&self, property: &str) {
        self.inline.remove_property(property).ok();
    }

    pub(crate) fn size_property_px(&self, property: &str) -> f64 {
        self.get(property)
            .strip_suffix("px")
            .and_then(|n| n.parse::<f64>().ok())
            .unwrap_or(0.0)
    }
}

/// Predicate identifying companion DOM elements owned by a web canvas window.
pub(crate) type OwnedFocusPredicate = Rc<RefCell<Option<Rc<dyn Fn(&EventTarget) -> bool>>>>;

/// Owned DOM canvas state, style, listeners, observers, and rAF redraw handle.
pub(crate) struct CanvasState {
    pub(crate) id: WindowId,
    pub(crate) window: Window,
    pub(crate) document: Document,
    pub(crate) raw: HtmlCanvasElement,
    pub(crate) style: CanvasStyle,
    pub(crate) has_focus: Rc<Cell<bool>>,
    pub(crate) owned_focus_target: OwnedFocusPredicate,
    pub(crate) prevent_default: Rc<Cell<bool>>,
    pub(crate) occlusion: super::turn_queue::WebOcclusionState,
    pub(crate) old_size: Cell<PhysicalSize<u32>>,
    pub(crate) current_size: Cell<PhysicalSize<u32>>,
    pub(crate) cursor: WebCursorHandler,
    pub(crate) listeners: CanvasInputListeners,
    pub(crate) resize_scale: Option<ResizeScaleObserver>,
    pub(crate) intersection: Option<IntersectionObserverHandle>,
    pub(crate) dark_mode: Option<MediaQueryListHandle>,
    pub(crate) animation_frame: Option<AnimationFrameRequest>,
    pub(crate) lifecycle_listeners: Vec<Box<dyn std::any::Any>>,
    owned_tabindex: bool,
    attrs_cleaned: bool,
}

impl CanvasState {
    /// Adopts an existing canvas or creates a new `<canvas>` according to `attrs`.
    pub(crate) fn create(
        id: WindowId,
        raw_handle_id: u32,
        window: Window,
        document: Document,
        attrs: &WindowAttributes,
    ) -> Result<Self, OsError> {
        let raw = if let Some(handle) = attrs.web.canvas.as_ref() {
            handle
                .to_html_canvas()
                .ok_or_else(|| OsError::new("WebCanvasHandle did not wrap an HtmlCanvasElement"))?
        } else if let Some(canvas_id) = attrs.web.canvas_id.as_deref() {
            document
                .get_element_by_id(canvas_id)
                .ok_or_else(|| OsError::new(format!("canvas #{canvas_id} not found")))?
                .dyn_into::<HtmlCanvasElement>()
                .map_err(|_| OsError::new(format!("element #{canvas_id} is not a <canvas>")))?
        } else {
            document
                .create_element("canvas")
                .map_err(|_| OsError::new("failed to create <canvas> element"))?
                .unchecked_into::<HtmlCanvasElement>()
        };

        // Adopt the canvas's own same-origin document and window (e.g. a `window.open` popup) so
        // listeners, observers, focus queries, DPR, and `requestAnimationFrame` follow that window.
        let (window, document) = raw
            .owner_document()
            .and_then(|doc| doc.default_view().map(|win| (win, doc)))
            .unwrap_or((window, document));

        raw.set_attribute("data-raw-handle", &raw_handle_id.to_string()).ok();

        if attrs.web.append && !raw.is_connected() {
            let body = document
                .body()
                .ok_or_else(|| OsError::new("document.body is unavailable"))?;
            body.append_child(&raw)
                .map_err(|_| OsError::new("failed to append <canvas> to document.body"))?;
        }

        // Leave `tabindex` untouched and skip `.focus()` when `active == false` so apps can
        // style the canvas before focusing without triggering browser scroll-into-view.
        let mut owned_tabindex = false;
        if attrs.active {
            if attrs.web.focusable && !raw.has_attribute("tabindex") {
                if raw.set_attribute("tabindex", "0").is_ok() {
                    owned_tabindex = true;
                }
            }
            raw.focus().ok();
        }

        let initially_focused = document.active_element().is_some_and(|el| {
            let canvas_el: &web_sys::Element = raw.as_ref();
            el == *canvas_el
        });

        let style = CanvasStyle::new(&window, &raw);
        let mut cursor = WebCursorHandler::new(raw.clone());
        cursor.set_cursor(attrs.cursor.clone());

        let scale = scale_factor(&window);
        let initial_size = PhysicalSize::new(
            (f64::from(raw.client_width().max(0)) * scale).round() as u32,
            (f64::from(raw.client_height().max(0)) * scale).round() as u32,
        );

        let state = Self {
            id,
            window,
            document,
            raw,
            style,
            has_focus: Rc::new(Cell::new(initially_focused)),
            owned_focus_target: Rc::new(RefCell::new(None)),
            prevent_default: Rc::new(Cell::new(attrs.web.prevent_default)),
            occlusion: super::turn_queue::WebOcclusionState::default(),
            old_size: Cell::new(initial_size),
            current_size: Cell::new(initial_size),
            cursor,
            listeners: CanvasInputListeners::default(),
            resize_scale: None,
            intersection: None,
            dark_mode: None,
            animation_frame: None,
            lifecycle_listeners: Vec::new(),
            owned_tabindex,
            attrs_cleaned: false,
        };

        if let Some(size) = attrs.inner_size {
            let _ = state.apply_css_size(size.to_logical(scale));
        }
        if let Some(min) = attrs.min_inner_size {
            state.set_min_size(Some(min.to_logical(scale)));
        }
        if let Some(max) = attrs.max_inner_size {
            state.set_max_size(Some(max.to_logical(scale)));
        }
        if let Some(pos) = attrs.position {
            state.set_position(pos.to_logical(scale));
        }
        if !attrs.title.is_empty() {
            state.raw.set_attribute("alt", &attrs.title).ok();
        }
        if attrs.fullscreen.is_some() {
            state.raw.request_fullscreen().ok();
        }
        Ok(state)
    }

    /// Re-synchronizes `has_focus` from `document.activeElement` (called right after listeners attach).
    pub(crate) fn sync_initial_focus(&self) {
        let focused = self.document.active_element().is_some_and(|el| {
            let canvas_el: &web_sys::Element = self.raw.as_ref();
            el == *canvas_el
        });
        self.has_focus.set(focused);
    }

    /// Detaches all DOM listeners, observers, media-query watchers, pending rAF callbacks,
    /// and removes owned backend DOM attributes (`data-raw-handle`, backend-added `tabindex`).
    pub(crate) fn remove_listeners(&mut self) {
        self.listeners.clear();
        self.lifecycle_listeners.clear();
        if let Ok(mut slot) = self.owned_focus_target.try_borrow_mut() {
            *slot = None;
        }
        self.resize_scale = None;
        self.intersection = None;
        self.dark_mode = None;
        if let Some(raf) = self.animation_frame.take() {
            raf.cancel();
        }
        if !self.attrs_cleaned {
            self.attrs_cleaned = true;
            self.raw.remove_attribute("data-raw-handle").ok();
            if self.owned_tabindex {
                self.raw.remove_attribute("tabindex").ok();
            }
        }
    }

    pub(crate) fn request_redraw(&self) {
        if let Some(raf) = &self.animation_frame {
            raf.request();
        }
    }

    pub(crate) fn position(&self) -> LogicalPosition<f64> {
        let bounds = self.raw.get_bounding_client_rect();
        let mut pos = LogicalPosition::new(bounds.x(), bounds.y());
        if self.raw.is_connected() && self.style.get("display") != "none" {
            pos.x += self.style.size_property_px("border-left-width")
                + self.style.size_property_px("padding-left");
            pos.y += self.style.size_property_px("border-top-width")
                + self.style.size_property_px("padding-top");
        }
        pos
    }

    fn adjust_border_box(&self, mut size: LogicalSize<f64>) -> LogicalSize<f64> {
        if self.style.get("box-sizing") == "border-box" {
            size.width += self.style.size_property_px("border-left-width")
                + self.style.size_property_px("border-right-width")
                + self.style.size_property_px("padding-left")
                + self.style.size_property_px("padding-right");
            size.height += self.style.size_property_px("border-top-width")
                + self.style.size_property_px("border-bottom-width")
                + self.style.size_property_px("padding-top")
                + self.style.size_property_px("padding-bottom");
        }
        size
    }

    /// Writes CSS `width`/`height` and returns a cloned [`ResizeScaleObserver`] to notify
    /// **after** the caller drops its `CanvasState` `RefCell` borrow.
    pub(crate) fn apply_css_size(&self, size: LogicalSize<f64>) -> Option<ResizeScaleObserver> {
        if !self.raw.is_connected() || self.style.get("display") == "none" {
            return None;
        }
        let s = self.adjust_border_box(size);
        self.style.set("width", &format!("{}px", s.width));
        self.style.set("height", &format!("{}px", s.height));
        self.resize_scale.clone()
    }

    pub(crate) fn set_min_size(&self, size: Option<LogicalSize<f64>>) {
        match size {
            Some(size) if self.raw.is_connected() && self.style.get("display") != "none" => {
                let s = self.adjust_border_box(size);
                self.style.set("min-width", &format!("{}px", s.width));
                self.style.set("min-height", &format!("{}px", s.height));
            }
            Some(_) => {}
            None => {
                self.style.remove("min-width");
                self.style.remove("min-height");
            }
        }
    }

    pub(crate) fn set_max_size(&self, size: Option<LogicalSize<f64>>) {
        match size {
            Some(size) if self.raw.is_connected() && self.style.get("display") != "none" => {
                let s = self.adjust_border_box(size);
                self.style.set("max-width", &format!("{}px", s.width));
                self.style.set("max-height", &format!("{}px", s.height));
            }
            Some(_) => {}
            None => {
                self.style.remove("max-width");
                self.style.remove("max-height");
            }
        }
    }

    pub(crate) fn set_position(&self, mut pos: LogicalPosition<f64>) {
        if self.raw.is_connected() && self.style.get("display") != "none" {
            pos.x -= self.style.size_property_px("margin-left")
                + self.style.size_property_px("border-left-width")
                + self.style.size_property_px("padding-left");
            pos.y -= self.style.size_property_px("margin-top")
                + self.style.size_property_px("border-top-width")
                + self.style.size_property_px("padding-top");
        }
        self.style.set("position", "fixed");
        self.style.set("left", &format!("{}px", pos.x));
        self.style.set("top", &format!("{}px", pos.y));
    }

    pub(crate) fn is_fullscreen(&self) -> bool {
        self.document.fullscreen_element().is_some_and(|el| {
            let canvas_el: &web_sys::Element = self.raw.as_ref();
            el == *canvas_el
        })
    }
}

/// Dispatches `ScaleFactorChanged` and optional follow-up `Resized` with **no** `CanvasState`
/// `RefCell` borrow held across user callbacks or observer notifications.
pub(crate) fn dispatch_scale_change(
    canvas: &Rc<RefCell<CanvasState>>,
    current_size: PhysicalSize<u32>,
    scale: f64,
    mut emit: impl FnMut(WindowEvent),
) {
    canvas.borrow().current_size.set(current_size);
    let size_cell = Arc::new(Mutex::new(current_size));
    emit(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
        inner_size_writer: InnerSizeWriter::new(Arc::downgrade(&size_cell)),
    });
    let requested = *size_cell.lock().unwrap_or_else(|e| e.into_inner());
    if requested != current_size {
        let observer = canvas.borrow().apply_css_size(requested.to_logical(scale));
        if let Some(obs) = observer {
            obs.notify_resize();
        }
    } else {
        let changed = canvas.borrow().old_size.replace(current_size) != current_size;
        if changed {
            emit(WindowEvent::Resized(current_size));
        }
    }
}