//! Cross-platform unbacked `NativeView` stub for targets without native view hosting yet
//! (such as Android). Allows application code to hold, clone, lay out, and test
//! `NativeView` without `#[cfg]` clutter.

use raw_window_handle::{DisplayHandle, HandleError, WindowHandle};

pub(crate) struct Backend;

impl Backend {
    #[inline]
    pub(crate) fn new(_id: super::NativeViewId) -> Self {
        Self
    }

    #[inline]
    pub(crate) fn is_backed(&self) -> bool {
        false
    }

    #[inline]
    pub(crate) fn in_window(&self) -> bool {
        false
    }

    #[inline]
    pub(crate) fn has_subviews(&self) -> bool {
        false
    }

    #[inline]
    pub(crate) fn supports_tab_focus(&self) -> bool {
        true
    }

    #[inline]
    pub(crate) fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        Err(HandleError::Unavailable)
    }

    #[inline]
    pub(crate) fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Err(HandleError::Unavailable)
    }

    #[cfg(target_os = "windows")]
    #[inline]
    pub(crate) fn dcomp_visual(&self) -> Option<*mut std::ffi::c_void> {
        None
    }

    #[cfg(target_os = "windows")]
    #[inline]
    pub(crate) fn dcomp_device(&self) -> Option<*mut std::ffi::c_void> {
        None
    }

    #[cfg(target_os = "windows")]
    #[inline]
    pub(crate) fn dcomp_generation(&self) -> u64 {
        0
    }

    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub(crate) fn html_element(&self) -> Option<web_sys::HtmlElement> {
        None
    }

    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub(crate) fn attach_element(&self, _element: &web_sys::Element) -> bool {
        false
    }

    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub(crate) fn detach_element(&self, _element: &web_sys::Element) -> bool {
        false
    }
}