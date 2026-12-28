//! Browser observers (`ResizeObserver`, `IntersectionObserver`, `MediaQueryList`) with
//! panic-safe [`DetachGuard`] teardown.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use js_sys::{Array, Function, Object};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    Document, Element, HtmlCanvasElement, IntersectionObserver, IntersectionObserverEntry,
    MediaQueryList, ResizeObserver, ResizeObserverBoxOptions, ResizeObserverEntry,
    ResizeObserverOptions, ResizeObserverSize, Window,
};

use crate::dpi::{LogicalSize, PhysicalSize};
use crate::window::Theme;

use super::canvas::CanvasStyle;
use super::detach::DetachGuard;

/// RAII handle for a `MediaQueryList` listener with panic-safe [`DetachGuard`] removal.
pub(crate) struct MediaQueryListHandle {
    mql: MediaQueryList,
    _detach: DetachGuard,
    closure: Closure<dyn FnMut()>,
}

impl MediaQueryListHandle {
    /// Registers a listener for `media_query` on `window`.
    pub(crate) fn new(
        window: &Window,
        media_query: &str,
        mut on_change: impl FnMut(&MediaQueryList) + 'static,
    ) -> Option<Self> {
        let mql = window.match_media(media_query).ok().flatten()?;
        let closure_mql = mql.clone();
        let closure = Closure::new(move || on_change(&closure_mql));
        let listener_fn: &Function = closure.as_ref().unchecked_ref();
        mql.add_listener_with_opt_callback(Some(listener_fn)).ok()?;
        let detach_mql = mql.clone();
        let detach_fn = listener_fn.clone();
        let _detach = DetachGuard::new(move || {
            detach_mql.remove_listener_with_opt_callback(Some(&detach_fn)).ok();
        });
        Some(Self { mql, _detach, closure })
    }
}

impl Drop for MediaQueryListHandle {
    fn drop(&mut self) {
        self.mql
            .remove_listener_with_opt_callback(Some(self.closure.as_ref().unchecked_ref()))
            .ok();
    }
}

/// RAII handle for a canvas `IntersectionObserver` that always reads the **latest** queued entry
/// (`entries.length().checked_sub(1)`, never `entries.get(0)`).
pub(crate) struct IntersectionObserverHandle {
    observer: IntersectionObserver,
    _detach: DetachGuard,
    _closure: Closure<dyn FnMut(Array)>,
}

fn construct_in_window<T: JsCast>(window: &Window, name: &str, callback: &Function) -> Option<T> {
    let ctor = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str(name)).ok()?;
    if !ctor.is_function() {
        return None;
    }
    let args = Array::of1(callback.as_ref());
    js_sys::Reflect::construct(ctor.unchecked_ref::<Function>(), &args)
        .ok()
        .map(JsCast::unchecked_into)
}

impl IntersectionObserverHandle {
    /// Observes `element` using `window`'s own `IntersectionObserver` constructor when available
    /// and delivers the latest `isIntersecting` boolean on each batch.
    pub(crate) fn new(
        window: &Window,
        element: &Element,
        mut on_change: impl FnMut(bool) + 'static,
    ) -> Option<Self> {
        let closure = Closure::new(move |entries: Array| {
            let Some(last) = entries.length().checked_sub(1) else {
                return;
            };
            let entry: IntersectionObserverEntry = entries.get(last).unchecked_into();
            on_change(entry.is_intersecting());
        });
        let cb: &Function = closure.as_ref().unchecked_ref();
        let observer = construct_in_window::<IntersectionObserver>(window, "IntersectionObserver", cb)
            .or_else(|| IntersectionObserver::new(cb).ok())?;
        observer.observe(element);
        let detach_observer = observer.clone();
        let _detach = DetachGuard::new(move || detach_observer.disconnect());
        Some(Self { observer, _detach, _closure: closure })
    }
}

impl Drop for IntersectionObserverHandle {
    fn drop(&mut self) {
        self.observer.disconnect();
    }
}

/// Watches `(prefers-color-scheme: dark)` and emits [`Theme::Dark`] or [`Theme::Light`].
pub(crate) fn theme_observer(
    window: &Window,
    mut on_theme: impl FnMut(Theme) + 'static,
) -> Option<MediaQueryListHandle> {
    MediaQueryListHandle::new(window, "(prefers-color-scheme: dark)", move |mql| {
        on_theme(if mql.matches() { Theme::Dark } else { Theme::Light });
    })
}

/// Tracks both physical canvas resizes (`ResizeObserver` with `devicePixelContentBoxSize` or CSS
/// fallback) and `devicePixelRatio` changes via a recursive `(resolution: {dpr}dppx)` media query.
#[derive(Clone)]
pub(crate) struct ResizeScaleObserver(Rc<ResizeScaleInner>);

struct ResizeScaleInner {
    window: Window,
    canvas: HtmlCanvasElement,
    style: CanvasStyle,
    mql: RefCell<Option<MediaQueryListHandle>>,
    observer: Option<ResizeObserver>,
    _observer_detach: Option<DetachGuard>,
    _observer_closure: Closure<dyn FnMut(Array, ResizeObserver)>,
    scale_handler: Box<dyn Fn(PhysicalSize<u32>, f64)>,
    resize_handler: Box<dyn Fn(PhysicalSize<u32>)>,
    notify_scale: Cell<bool>,
}

impl ResizeScaleObserver {
    /// Creates and attaches the canvas `ResizeObserver` and recursive `devicePixelRatio` watcher.
    pub(crate) fn new(
        window: Window,
        _document: Document,
        canvas: HtmlCanvasElement,
        style: CanvasStyle,
        scale_handler: impl Fn(PhysicalSize<u32>, f64) + 'static,
        resize_handler: impl Fn(PhysicalSize<u32>) + 'static,
    ) -> Option<Self> {
        let inner = Rc::<ResizeScaleInner>::new_cyclic(|weak| {
            let mql = create_dpr_mql(&window, {
                let weak = weak.clone();
                move |mql| {
                    if let Some(this) = weak.upgrade() {
                        this.handle_scale(mql);
                    }
                }
            });
            let observer_closure = Closure::new({
                let weak = weak.clone();
                move |entries: Array, _| {
                    if let Some(this) = weak.upgrade() {
                        let size = this.process_entries(entries);
                        if this.notify_scale.replace(false) {
                            (this.scale_handler)(size, super::scale_factor(&this.window));
                        } else {
                            (this.resize_handler)(size);
                        }
                    }
                }
            });
            let cb: &Function = observer_closure.as_ref().unchecked_ref();
            let created = construct_in_window::<ResizeObserver>(&window, "ResizeObserver", cb)
                .or_else(|| ResizeObserver::new(cb).ok());
            let (observer, _observer_detach) = match created {
                Some(obs) => {
                    observe_canvas(&obs, &canvas);
                    let detach_obs = obs.clone();
                    let guard = DetachGuard::new(move || detach_obs.disconnect());
                    (Some(obs), Some(guard))
                }
                None => (None, None),
            };
            ResizeScaleInner {
                window,
                canvas,
                style,
                mql: RefCell::new(mql),
                observer,
                _observer_detach,
                _observer_closure: observer_closure,
                scale_handler: Box::new(scale_handler),
                resize_handler: Box::new(resize_handler),
                notify_scale: Cell::new(false),
            }
        });
        inner.observer.is_some().then_some(Self(inner))
    }

    /// Manually re-reads canvas dimensions after programmatic CSS resizing.
    /// Must be invoked with no `CanvasState` `RefCell` borrow held.
    pub(crate) fn notify_resize(&self) {
        self.0.notify();
    }

    /// Re-registers the canvas with `ResizeObserver` so the browser reports its current box on
    /// the next rendering frame even when it matches the previously reported size.
    pub(crate) fn reobserve(&self) {
        if let Some(observer) = &self.0.observer {
            observer.unobserve(&self.0.canvas);
            observe_canvas(observer, &self.0.canvas);
        }
    }
}

impl ResizeScaleInner {
    fn handle_scale(self: Rc<Self>, mql: &MediaQueryList) {
        if mql.matches() {
            return;
        }
        let weak = Rc::downgrade(&self);
        let next = create_dpr_mql(&self.window, move |next_mql| {
            if let Some(this) = weak.upgrade() {
                this.handle_scale(next_mql);
            }
        });
        self.mql.replace(next);
        self.notify_scale.set(true);
        self.notify();
    }

    fn notify(&self) {
        if !self.canvas.is_connected() || self.style.get("display") == "none" {
            let size = PhysicalSize::new(0, 0);
            if self.notify_scale.replace(false) {
                (self.scale_handler)(size, super::scale_factor(&self.window));
            } else {
                (self.resize_handler)(size);
            }
            return;
        }
        if has_device_pixel_support()
            && let Some(observer) = &self.observer
        {
            observer.unobserve(&self.canvas);
            observe_canvas(observer, &self.canvas);
            return;
        }
        let mut size = LogicalSize::new(
            self.style.size_property_px("width"),
            self.style.size_property_px("height"),
        );
        if self.style.get("box-sizing") == "border-box" {
            size.width -= self.style.size_property_px("border-left-width")
                + self.style.size_property_px("border-right-width")
                + self.style.size_property_px("padding-left")
                + self.style.size_property_px("padding-right");
            size.height -= self.style.size_property_px("border-top-width")
                + self.style.size_property_px("border-bottom-width")
                + self.style.size_property_px("padding-top")
                + self.style.size_property_px("padding-bottom");
        }
        let scale = super::scale_factor(&self.window);
        let phys = LogicalSize::new(size.width.max(0.0), size.height.max(0.0)).to_physical(scale);
        if self.notify_scale.replace(false) {
            (self.scale_handler)(phys, scale);
        } else {
            (self.resize_handler)(phys);
        }
    }

    fn process_entries(&self, entries: Array) -> PhysicalSize<u32> {
        let Some(last) = entries.length().checked_sub(1) else {
            return PhysicalSize::new(0, 0);
        };
        let entry: ResizeObserverEntry = entries.get(last).unchecked_into();
        if !has_device_pixel_support() {
            let rect = entry.content_rect();
            return LogicalSize::new(rect.width(), rect.height())
                .to_physical(super::scale_factor(&self.window));
        }
        let dp_sizes = entry.device_pixel_content_box_size();
        if dp_sizes.length() == 0 {
            let rect = entry.content_rect();
            return LogicalSize::new(rect.width(), rect.height())
                .to_physical(super::scale_factor(&self.window));
        }
        let box_size: ResizeObserverSize = dp_sizes.get(0).unchecked_into();
        let writing_mode = self.style.get("writing-mode");
        if writing_mode.is_empty() {
            return PhysicalSize::new(0, 0);
        }
        let horizontal = writing_mode.starts_with("horizontal")
            || matches!(writing_mode.as_str(), "lr" | "lr-tb" | "rl");
        let vertical = writing_mode.starts_with("vertical")
            || writing_mode.starts_with("sideways")
            || matches!(writing_mode.as_str(), "tb" | "tb-lr" | "tb-rl");
        if horizontal || !vertical {
            PhysicalSize::new(
                box_size.inline_size().max(0.0) as u32,
                box_size.block_size().max(0.0) as u32,
            )
        } else {
            PhysicalSize::new(
                box_size.block_size().max(0.0) as u32,
                box_size.inline_size().max(0.0) as u32,
            )
        }
    }
}

impl Drop for ResizeScaleInner {
    fn drop(&mut self) {
        if let Some(observer) = &self.observer {
            observer.disconnect();
        }
    }
}

fn create_dpr_mql(
    window: &Window,
    on_change: impl FnMut(&MediaQueryList) + 'static,
) -> Option<MediaQueryListHandle> {
    let dpr = super::scale_factor(window);
    let query = format!("(resolution: {dpr}dppx), (-webkit-device-pixel-ratio: {dpr})");
    MediaQueryListHandle::new(window, &query, on_change)
}

fn observe_canvas(observer: &ResizeObserver, canvas: &HtmlCanvasElement) {
    if has_device_pixel_support() {
        let options = ResizeObserverOptions::new();
        options.set_box(ResizeObserverBoxOptions::DevicePixelContentBox);
        observer.observe_with_options(canvas, &options);
    } else {
        observer.observe(canvas);
    }
}

fn has_device_pixel_support() -> bool {
    thread_local! {
        static SUPPORTED: bool = {
            #[wasm_bindgen]
            extern "C" {
                type ResizeObserverEntryExt;

                #[wasm_bindgen(js_class = ResizeObserverEntry, static_method_of = ResizeObserverEntryExt, getter)]
                fn prototype() -> Object;
            }
            let proto = ResizeObserverEntryExt::prototype();
            !Object::get_own_property_descriptor(
                &proto,
                &JsValue::from_str("devicePixelContentBoxSize"),
            )
            .is_undefined()
        };
    }
    SUPPORTED.with(|v| *v)
}