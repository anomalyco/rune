//! Per-slot browser (`wasm32`) DOM host owning an outer clip `<div>` and an inner app-facing
//! container `<div>` exposed via [`NativeView::html_element`](super::super::NativeView::html_element)
//! and [`HasWindowHandle`](rune_window::raw_window_handle::HasWindowHandle) (`WebWindowHandle`).

#![allow(unsafe_code)]

use std::cell::Cell;
use std::sync::atomic::{AtomicU32, Ordering};

use wasm_bindgen::JsCast;
use rune_window::raw_window_handle::{DisplayHandle, HandleError, RawDisplayHandle, RawWindowHandle, WebDisplayHandle, WebWindowHandle, WindowHandle};

use super::super::NativeViewId;

static NEXT_WEB_HANDLE_ID: AtomicU32 = AtomicU32::new(1);

fn next_raw_handle_id() -> u32 {
    loop {
        let id = NEXT_WEB_HANDLE_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

fn create_dom_pair(id: NativeViewId, raw_handle_id: u32) -> Option<(web_sys::HtmlElement, web_sys::HtmlElement)> {
    let doc = web_sys::window()?.document()?;
    let clip_el: web_sys::HtmlElement = doc.create_element("div").ok()?.dyn_into().ok()?;
    clip_el.set_attribute("data-rune-native-view-id", &id.get().to_string()).ok()?;
    clip_el.style().set_css_text(
        "position:absolute;left:0;top:0;display:none;overflow:hidden;box-sizing:border-box;margin:0;padding:0;border:0;pointer-events:none;",
    );

    let container_el: web_sys::HtmlElement = doc.create_element("div").ok()?.dyn_into().ok()?;
    container_el.set_attribute("data-rune-native-view-container", "").ok()?;
    container_el.set_attribute("data-raw-handle", &raw_handle_id.to_string()).ok()?;
    container_el.style().set_css_text(
        "position:absolute;left:0;top:0;width:0;height:0;overflow:hidden;box-sizing:border-box;margin:0;padding:0;border:0;pointer-events:auto;",
    );
    clip_el.append_child(&container_el).ok()?;
    Some((clip_el, container_el))
}

/// Per-slot browser DOM RAII wrapper owning `(clip_el, container_el)` on the main thread.
///
/// While unmounted or behind a modal, `clip_el` stays attached to its canvas's
/// `[data-rune-native-views]` layer with `display: none` so embedded `<iframe>` state and
/// [`NativeView::in_window`](super::super::NativeView::in_window) survive across conditional
/// unmounts. Dropping the last clone removes `clip_el` from the DOM cleanly.
#[doc(hidden)] pub struct Backend {
    raw_handle_id: u32,
    clip_el: Option<web_sys::HtmlElement>,
    container_el: Option<web_sys::HtmlElement>,
    attached_host: Cell<u64>,
}

impl Backend {
    #[doc(hidden)] pub fn new(id: NativeViewId) -> Self {
        let raw_handle_id = next_raw_handle_id();
        let (clip_el, container_el) = match create_dom_pair(id, raw_handle_id) {
            Some((clip, container)) => (Some(clip), Some(container)),
            None => (None, None),
        };
        Self {
            raw_handle_id,
            clip_el,
            container_el,
            attached_host: Cell::new(0),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn is_backed(&self) -> bool {
        self.clip_el.is_some() && self.container_el.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn in_window(&self) -> bool {
        self.attached_host.get() != 0
            && self.clip_el.as_ref().is_some_and(|el| el.parent_element().is_some())
    }

    #[inline]
    #[doc(hidden)] pub fn has_subviews(&self) -> bool {
        self.container_el.as_ref().is_some_and(|el| el.child_element_count() > 0)
    }

    #[inline]
    #[doc(hidden)] pub fn supports_tab_focus(&self) -> bool {
        true
    }

    #[doc(hidden)] pub fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        if !self.is_backed() {
            return Err(HandleError::Unavailable);
        }
        let raw = RawWindowHandle::Web(WebWindowHandle::new(self.raw_handle_id));
        // SAFETY: `self` owns the live `container_el` DOM element carrying
        // `data-raw-handle="<raw_handle_id>"` for at least the lifetime of `&self`.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }

    #[doc(hidden)] pub fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        if !self.is_backed() {
            return Err(HandleError::Unavailable);
        }
        let raw = RawDisplayHandle::Web(WebDisplayHandle::new());
        // SAFETY: `WebDisplayHandle` carries no raw pointer and `is_backed()` verified live DOM
        // backing; `DisplayHandle` borrows `&self`.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }

    /// Returns a cloned handle to the inner host container `<div>`, if backed.
    #[inline]
    #[doc(hidden)] pub fn html_element(&self) -> Option<web_sys::HtmlElement> {
        self.container_el.clone()
    }

    /// Appends `element` as a direct child of the inner host container `<div>`.
    #[doc(hidden)] pub fn attach_element(&self, element: &web_sys::Element) -> bool {
        let Some(container) = self.container_el.as_ref() else {
            return false;
        };
        container.append_child(element).is_ok()
    }

    /// Detaches `element` if it is currently a direct child of this slot's inner host container.
    #[doc(hidden)] pub fn detach_element(&self, element: &web_sys::Element) -> bool {
        let Some(container) = self.container_el.as_ref() else {
            return false;
        };
        let Some(parent) = element.parent_element() else {
            return false;
        };
        let container_el: &web_sys::Element = container.as_ref();
        if parent != *container_el {
            return false;
        }
        container.remove_child(element).is_ok()
    }

    #[inline]
    #[doc(hidden)] pub fn dom_pair(&self) -> Option<(&web_sys::HtmlElement, &web_sys::HtmlElement)> {
        self.clip_el.as_ref().zip(self.container_el.as_ref())
    }

    #[inline]
    #[doc(hidden)] pub fn is_attached_to(&self, host_id: u64) -> bool {
        self.attached_host.get() == host_id
            && self.clip_el.as_ref().is_some_and(|el| el.parent_element().is_some())
    }

    #[doc(hidden)] pub fn set_passes_scroll(&self, passes_scroll: bool) {
        let Some(clip) = self.clip_el.as_ref() else {
            return;
        };
        if passes_scroll {
            clip.set_attribute("data-rune-passes-scroll", "").ok();
        } else {
            clip.remove_attribute("data-rune-passes-scroll").ok();
        }
    }

    #[doc(hidden)] pub fn set_forwards_keys(&self, forwards_keys: bool) {
        let Some(clip) = self.clip_el.as_ref() else {
            return;
        };
        if forwards_keys {
            clip.set_attribute("data-rune-forwards-keys", "").ok();
        } else {
            clip.remove_attribute("data-rune-forwards-keys").ok();
        }
    }

    #[doc(hidden)] pub fn set_slot_name(&self, name: &str) {
        let Some(container) = self.container_el.as_ref() else {
            return;
        };
        if name.is_empty() {
            container.remove_attribute("data-rune-slot").ok();
        } else {
            container.set_attribute("data-rune-slot", name).ok();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn set_attached_host(&self, host_id: u64) {
        self.attached_host.set(host_id);
    }

    #[doc(hidden)] pub fn detach_from_host(&self, host_id: u64) {
        if self.attached_host.get() != host_id {
            return;
        }
        if let Some(clip) = self.clip_el.as_ref() {
            clip.remove();
        }
        self.attached_host.set(0);
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        if let Some(clip) = self.clip_el.take() {
            clip.remove();
        }
        self.container_el = None;
        self.attached_host.set(0);
    }
}
