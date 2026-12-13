//! JS surface bridge (`globalThis.rune.surface(id)`) for pushing browser `VideoFrame`,
//! `ImageBitmap`, `HTMLCanvasElement`, `OffscreenCanvas`, and `HTMLVideoElement` frames directly
//! into a registered [`NativeSurface`](crate::NativeSurface) on `wasm32`.

use std::cell::Cell;
use std::rc::Rc;

use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

#[wasm_bindgen(module = "/src/platform/web/native_surfaces.js")]
extern "C" {
    #[wasm_bindgen(js_name = installSurface)]
    fn install_surface_js(
        id: &str,
        on_push: &js_sys::Function,
        on_clear: &js_sys::Function,
    ) -> js_sys::Function;
}

/// Drop guard keeping a [`NativeSurface`](crate::NativeSurface) registered at
/// `globalThis.rune.surface(id)` on `wasm32`.
///
/// Dropping this handle unregisters `id` from `globalThis.rune.surface` without affecting any
/// newer registration that replaced the same `id`.
#[must_use = "dropping WebSurfaceHandle immediately unregisters the JS surface endpoint"]
pub struct WebSurfaceHandle {
    id: String,
    dispose: js_sys::Function,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    _on_push: Closure<dyn FnMut(JsValue) -> String>,
    _on_clear: Closure<dyn FnMut()>,
}

impl std::fmt::Debug for WebSurfaceHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebSurfaceHandle").field("id", &self.id).finish()
    }
}

impl WebSurfaceHandle {
    /// The string identifier registered under `globalThis.rune.surface(id)`.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
}

impl Drop for WebSurfaceHandle {
    fn drop(&mut self) {
        self.dispose.call0(&JsValue::UNDEFINED).ok();
    }
}

/// Exposes `surface` to page JavaScript at `globalThis.rune.surface(id)` with `.push(frame)` and
/// `.clear()`, returning a drop-guarded [`WebSurfaceHandle`].
///
/// JavaScript WebCodecs, WebGPU, or ML producers can call `rune.surface(id).push(frame)` with a
/// `VideoFrame`, `ImageBitmap`, `HTMLCanvasElement`, `OffscreenCanvas`, or `HTMLVideoElement`.
/// Each push validates dimensions (`1..=8192`), publishes latest-wins into `surface` with zero
/// WASM linear-memory pixel copy, and wakes the Rune window automatically.
pub fn register_surface(
    id: impl Into<String>,
    surface: &crate::NativeSurface,
) -> Result<WebSurfaceHandle, String> {
    let id = id.into();
    if id.is_empty() {
        return Err("web surface id must not be empty".into());
    }
    let next_id = Rc::new(Cell::new(1u64));
    let push_surface = surface.clone();
    let on_push = Closure::<dyn FnMut(JsValue) -> String>::new(move |frame: JsValue| {
        let image = match crate::native_surface::web::WebExternalImage::from_js_value(frame) {
            Ok(image) => image,
            Err(err) => return err,
        };
        let frame_id = next_id.get();
        next_id.set(frame_id.wrapping_add(1).max(1));
        if let Err(err) = push_surface.push_web_external(image, frame_id) {
            return err;
        }
        super::page::wake_app();
        String::new()
    });
    let clear_surface = surface.clone();
    let on_clear = Closure::<dyn FnMut()>::new(move || {
        clear_surface.clear();
        super::page::wake_app();
    });
    let dispose = install_surface_js(
        &id,
        on_push.as_ref().unchecked_ref(),
        on_clear.as_ref().unchecked_ref(),
    );
    let cleanup_dispose = dispose.clone();
    let _panic_cleanup = super::panic_hook::register_cleanup(move || {
        cleanup_dispose.call0(&JsValue::UNDEFINED).ok();
    });
    Ok(WebSurfaceHandle {
        id,
        dispose,
        _panic_cleanup,
        _on_push: on_push,
        _on_clear: on_clear,
    })
}