//! External browser image sources (`ImageBitmap`, `OffscreenCanvas`, `HtmlCanvasElement`,
//! `VideoFrame`, `HtmlVideoElement`) for [`super::WebGpuQueue::copy_external_image_to_texture`].

use core::any::Any;

use wasm_bindgen::{JsCast, JsValue};

use crate::types::Origin2d;

/// Source object for [`super::WebGpuQueue::copy_external_image_to_texture`], matching `rune-media`.
#[derive(Clone, Debug)]
pub enum ExternalImageSource {
    VideoFrame(web_sys::VideoFrame),
    ImageBitmap(web_sys::ImageBitmap),
    HTMLCanvasElement(web_sys::HtmlCanvasElement),
    OffscreenCanvas(web_sys::OffscreenCanvas),
    HTMLVideoElement(web_sys::HtmlVideoElement),
}

#[inline]
fn has_global_ctor(name: &str) -> bool {
    js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str(name))
        .is_ok_and(|v| v.is_function())
}

impl ExternalImageSource {
    pub(super) fn as_js_value(&self) -> &JsValue {
        match self {
            Self::VideoFrame(v) => v.as_ref(),
            Self::ImageBitmap(v) => v.as_ref(),
            Self::HTMLCanvasElement(v) => v.as_ref(),
            Self::OffscreenCanvas(v) => v.as_ref(),
            Self::HTMLVideoElement(v) => v.as_ref(),
        }
    }

    /// Downcasts a type-erased [`JsValue`] (for example from
    /// `rune_image::StandaloneUpload::take_external_gpu_source`) into a supported WebGPU external
    /// image source without requiring callers such as `rune-render` to depend on `wasm-bindgen`.
    ///
    /// Probes each constructor on the global object before calling `JsCast::dyn_ref` so checking
    /// `HTMLCanvasElement` inside a Web Worker (or `OffscreenCanvas` where absent) never throws a
    /// `ReferenceError`.
    #[must_use]
    pub fn from_any_js(any: &dyn Any) -> Option<Self> {
        let js = any.downcast_ref::<JsValue>()?;
        if js.is_null() || js.is_undefined() {
            return None;
        }
        if has_global_ctor("ImageBitmap")
            && let Some(bmp) = js.dyn_ref::<web_sys::ImageBitmap>()
        {
            return Some(Self::ImageBitmap(bmp.clone()));
        }
        if has_global_ctor("OffscreenCanvas")
            && let Some(canvas) = js.dyn_ref::<web_sys::OffscreenCanvas>()
        {
            return Some(Self::OffscreenCanvas(canvas.clone()));
        }
        if has_global_ctor("HTMLCanvasElement")
            && let Some(canvas) = js.dyn_ref::<web_sys::HtmlCanvasElement>()
        {
            return Some(Self::HTMLCanvasElement(canvas.clone()));
        }
        None
    }
}

/// Source descriptor for [`super::WebGpuQueue::copy_external_image_to_texture`].
#[derive(Clone, Debug)]
pub struct CopyExternalImageSourceInfo {
    pub source: ExternalImageSource,
    pub origin: Origin2d,
    pub flip_y: bool,
}
