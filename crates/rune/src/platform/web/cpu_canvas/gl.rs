//! WebGL2 `texSubImage2D` upload backend for [`super::CpuCanvas`] (`cpu_canvas_gl.js`).
//!
//! This is solely a dirty-rect uploader for CPU-rendered frames, distinct from the retired WebGL2
//! GPU renderer (`rune/webgl` is now a deprecated no-op alias). Keeps all WebGL2 calls in JS so
//! `rune` needs zero extra `web-sys` features. Only [`super::CpuCanvas::under`] sibling canvases
//! promote to WebGL2; the host/GPU canvas (`over`) and in-place [`super::CpuCanvas::on`] canvases
//! are never touched with `getContext("webgl2")`.

use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::*};

use super::super::web_math::cpu_canvas::{CpuBackingCap, cpu_strip_height, dirty_rect_row_slice};
use super::super::{EventLoopProxy, Wake};
use super::{Backend, CpuCanvas, create_2d_context, is_mobile};

/// Number of `Boot` (`PendingGpu`) frames to paint on `"2d"` before lazily promoting the sibling
/// underlay canvas to WebGL2, avoiding WebGL2 context/shader startup on fast (~50 ms) WebGPU
/// handovers while accelerating slower multi-second handovers.
const BOOT_FRAMES_BEFORE_GL: u8 = 3;

#[wasm_bindgen(module = "/src/platform/web/cpu_canvas_gl.js")]
extern "C" {
    #[wasm_bindgen(js_name = allowWebgl2)]
    fn allow_webgl2_js() -> bool;

    #[wasm_bindgen(catch, js_name = createGlUploader)]
    fn create_gl_uploader_js(
        canvas: &web_sys::HtmlCanvasElement,
        transparent: bool,
        on_lost: &JsValue,
    ) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(js_name = isGlLost)]
    fn is_gl_lost_js(state: &JsValue) -> bool;

    #[wasm_bindgen(catch, js_name = uploadGlRects)]
    fn upload_gl_rects_js(
        state: &JsValue,
        bgra_bytes: &[u8],
        width: u32,
        height: u32,
        rects: &[u32],
        full_upload: bool,
    ) -> Result<bool, JsValue>;

    #[wasm_bindgen(js_name = disposeGlUploader)]
    fn dispose_gl_uploader_js(state: &JsValue, canvas: &web_sys::HtmlCanvasElement);
}

/// Owned handle to a JS `cpu_canvas_gl.js` WebGL2 uploader state object.
pub(super) struct GlUploader {
    state: JsValue,
    /// Keeps the `webglcontextlost` wake closure alive until `dispose` removes the DOM listener.
    on_lost: Option<Closure<dyn FnMut()>>,
    /// Reusable flat `[x0, y0, rw, rh, ...]` scratch for one WASM->JS call per frame.
    rects: Vec<u32>,
}

impl GlUploader {
    pub(super) fn try_new(
        canvas: &web_sys::HtmlCanvasElement,
        transparent: bool,
        wake: Option<&EventLoopProxy<Wake>>,
    ) -> Option<Self> {
        let on_lost = wake.map(|proxy| {
            let proxy = proxy.clone();
            Closure::<dyn FnMut()>::new(move || {
                proxy.send_event(Wake::App).ok();
            })
        });
        let undef = JsValue::UNDEFINED;
        let on_lost_js: &JsValue = on_lost.as_ref().map_or(&undef, |c| c.as_ref());
        let state = create_gl_uploader_js(canvas, transparent, on_lost_js).ok()?;
        if state.is_null() || state.is_undefined() {
            return None;
        }
        Some(Self {
            state,
            on_lost,
            rects: Vec::new(),
        })
    }

    pub(super) fn is_lost(&self) -> bool {
        is_gl_lost_js(&self.state)
    }

    pub(super) fn upload(
        &mut self,
        buffer: &[u8],
        rects: &[[u32; 4]],
        w: u32,
        h: u32,
        full_upload: bool,
    ) -> Option<u64> {
        if self.is_lost() {
            return None;
        }
        let mut px = 0u64;
        self.rects.clear();
        if full_upload {
            px = u64::from(w) * u64::from(h);
        } else {
            for &rect in rects {
                if let Some(u) = dirty_rect_row_slice(w, h, rect) {
                    self.rects.extend_from_slice(&[u.x0, u.y0, u.rw, u.rh]);
                    px += u64::from(u.rw) * u64::from(u.rh);
                }
            }
            if self.rects.is_empty() {
                return Some(0);
            }
        }
        match upload_gl_rects_js(&self.state, buffer, w, h, &self.rects, full_upload) {
            Ok(true) => Some(px),
            Ok(false) | Err(_) => None,
        }
    }

    pub(super) fn dispose(mut self, canvas: &web_sys::HtmlCanvasElement) {
        self.rects = Vec::new();
        dispose_gl_uploader_js(&self.state, canvas);
        drop(self.on_lost.take());
    }
}

fn create_underlay_canvas(
    template: &web_sys::HtmlCanvasElement,
    over: &web_sys::HtmlCanvasElement,
    width: u32,
    height: u32,
) -> Option<web_sys::HtmlCanvasElement> {
    let document = template
        .owner_document()
        .or_else(|| over.owner_document())?;
    let canvas: web_sys::HtmlCanvasElement =
        document.create_element("canvas").ok()?.dyn_into().ok()?;
    let css = template.style().css_text();
    if css.is_empty() {
        canvas.style().set_css_text(&format!(
            "{};pointer-events:none;opacity:1",
            over.style().css_text()
        ));
    } else {
        canvas.style().set_css_text(&css);
    }
    if let Some(cls) = template.get_attribute("class")
        && !cls.is_empty()
    {
        canvas.set_attribute("class", &cls).ok();
    }
    canvas.set_attribute("aria-hidden", "true").ok();
    canvas.set_attribute("data-rune-cpu", "").ok();
    canvas.set_width(width);
    canvas.set_height(height);
    Some(canvas)
}

impl CpuCanvas {
    /// Installs the event-loop wake proxy notified when the WebGL2 underlay loses its context.
    pub(crate) fn set_wake(&mut self, proxy: &EventLoopProxy<Wake>) {
        self.wake = Some(proxy.clone());
    }

    /// Returns `true` when an active WebGL2 underlay lost its context and needs a 2D redraw.
    pub(crate) fn is_gl_lost(&self) -> bool {
        matches!(&self.backend, Backend::WebGl2(gl) if gl.is_lost())
    }

    /// Permanently keeps this `CpuCanvas` on `"2d"` (for `CpuFirst::Only` or `WebGlLost` fallback).
    pub(crate) fn disable_gl(&mut self) {
        self.gl_disabled = true;
        if matches!(self.backend, Backend::WebGl2(_))
            && let Backend::WebGl2(gl) = std::mem::replace(&mut self.backend, Backend::Released)
        {
            gl.dispose(&self.canvas);
            self.canvas.set_width(0);
            self.canvas.set_height(0);
            self.size = (0, 0);
            self.painter.forget();
        }
    }

    pub(super) fn should_promote_gl(&self, allow_gl: bool) -> bool {
        if !allow_gl || self.gl_disabled || self.over.is_none() {
            return false;
        }
        !matches!(self.cap, CpuBackingCap::Boot) || self.boot_frames >= BOOT_FRAMES_BEFORE_GL
    }

    fn insert_underlay_before_current(&self, next: &web_sys::HtmlCanvasElement) -> bool {
        let Some(over) = &self.over else { return false };
        let anchor = if self.canvas.parent_node().is_some() {
            &self.canvas
        } else {
            over
        };
        let Some(parent) = anchor.parent_node() else {
            return false;
        };
        parent.insert_before(next, Some(anchor)).is_ok()
    }

    fn try_promote_to_gl(&mut self, w: u32, h: u32) -> Option<u64> {
        let over = self.over.as_ref()?;
        if !allow_webgl2_js() {
            self.gl_disabled = true;
            return None;
        }
        let next = create_underlay_canvas(&self.canvas, over, w, h)?;
        let Some(mut gl) = GlUploader::try_new(&next, self.transparent, self.wake.as_ref()) else {
            self.gl_disabled = true;
            return None;
        };
        if !self.insert_underlay_before_current(&next) {
            gl.dispose(&next);
            next.set_width(0);
            next.set_height(0);
            return None;
        }
        let Some(px) = gl.upload(&self.buffer, &[], w, h, true) else {
            gl.dispose(&next);
            next.set_width(0);
            next.set_height(0);
            next.remove();
            self.gl_disabled = true;
            return None;
        };
        let old = std::mem::replace(&mut self.canvas, next);
        old.set_width(0);
        old.set_height(0);
        old.remove();
        self.backend = Backend::WebGl2(gl);
        self.rgba_strip = Vec::new();
        Some(px)
    }

    fn demote_underlay_to_2d(&mut self, w: u32, h: u32, disable_gl: bool) -> bool {
        if disable_gl {
            self.gl_disabled = true;
        }
        if matches!(self.backend, Backend::Canvas2d { .. }) {
            return true;
        }
        let created = self.over.as_ref().and_then(|over| {
            let next = create_underlay_canvas(&self.canvas, over, w, h)?;
            let Some(ctx) = create_2d_context(&next, self.transparent) else {
                next.set_width(0);
                next.set_height(0);
                return None;
            };
            if !self.insert_underlay_before_current(&next) {
                next.set_width(0);
                next.set_height(0);
                return None;
            }
            Some((next, ctx))
        });
        let Some((next, ctx)) = created else {
            if disable_gl || self.is_gl_lost() {
                self.dispose_gl_if_active();
            }
            return false;
        };
        let old = std::mem::replace(&mut self.canvas, next);
        if let Backend::WebGl2(gl) =
            std::mem::replace(&mut self.backend, Backend::Canvas2d { ctx, image: None })
        {
            gl.dispose(&old);
        }
        old.set_width(0);
        old.set_height(0);
        old.remove();
        true
    }

    /// Ensures the active 2D backend has an allocated `ImageData` strip, returning whether a new
    /// strip was allocated (requiring a full upload of `self.buffer`).
    fn ensure_2d_image(&mut self, w: u32, h: u32) -> Option<bool> {
        let Backend::Canvas2d { ctx, image } = &mut self.backend else {
            return None;
        };
        if image.is_some() {
            return Some(false);
        }
        *image = ctx
            .create_image_data_with_sw_and_sh(
                f64::from(w),
                f64::from(cpu_strip_height(w, h, is_mobile())),
            )
            .ok();
        image.is_some().then_some(true)
    }

    /// Uploads `rects` (or the full `(w, h)` frame when `full_upload` is `true`) via WebGL2 when
    /// active/promoted, falling back to `"2d"` with zero blank frame on loss or when disallowed.
    pub(super) fn upload_frame(
        &mut self,
        rects: &[[u32; 4]],
        w: u32,
        h: u32,
        full_upload: bool,
        allow_gl: bool,
        measure: bool,
    ) -> Option<(u64, f64)> {
        let mut force_full = full_upload;
        if !allow_gl && matches!(self.backend, Backend::WebGl2(_)) {
            if !self.demote_underlay_to_2d(w, h, false) {
                return None;
            }
            force_full = true;
        }
        if matches!(self.backend, Backend::WebGl2(_)) {
            let uploaded = if let Backend::WebGl2(gl) = &mut self.backend {
                gl.upload(&self.buffer, rects, w, h, force_full)
            } else {
                None
            };
            if let Some(px) = uploaded {
                return Some((px, 0.0));
            }
            if !self.demote_underlay_to_2d(w, h, true) {
                return None;
            }
            force_full = true;
        } else if self.should_promote_gl(allow_gl)
            && let Some(px) = self.try_promote_to_gl(w, h)
        {
            return Some((px, 0.0));
        }
        if matches!(self.backend, Backend::Released) {
            if !self.demote_underlay_to_2d(w, h, false) {
                return None;
            }
            force_full = true;
        }
        if self.ensure_2d_image(w, h)? {
            force_full = true;
        }
        let full = [[0, 0, w, h]];
        let upload_rects = if force_full { full.as_slice() } else { rects };
        self.upload_rects_2d(upload_rects, w, h, measure)
    }

    pub(super) fn dispose_gl_if_active(&mut self) {
        if matches!(self.backend, Backend::WebGl2(_))
            && let Backend::WebGl2(gl) = std::mem::replace(&mut self.backend, Backend::Released)
        {
            gl.dispose(&self.canvas);
        }
    }
}
