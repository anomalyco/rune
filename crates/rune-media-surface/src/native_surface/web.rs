//! Browser (`wasm32`) external image handles pushed onto [`NativeSurface`] without copying
//! pixels through WASM linear memory.
//!
//! Accepts WebCodecs [`web_sys::VideoFrame`], [`web_sys::ImageBitmap`],
//! [`web_sys::HtmlCanvasElement`], [`web_sys::OffscreenCanvas`], and
//! [`web_sys::HtmlVideoElement`]. On WebGPU, every source uploads directly through
//! `Queue::copy_external_image_to_texture`; on WebGL2, unflipped/unpremultiplied `ImageBitmap`,
//! `HTMLCanvasElement`, and `HTMLVideoElement` upload directly while `VideoFrame`,
//! `OffscreenCanvas`, and flipped or premultiplied `ImageBitmap` stage through a reusable hidden
//! 2D `HTMLCanvasElement` so `wgpu`'s downlevel GLES backend never rejects or panics and pixel
//! bytes never cross into WASM memory. On the CPU 2D canvas fallback, frames composite directly through
//! `CanvasRenderingContext2d::drawImage`.

pub(crate) mod state;

pub use state::{
    MAX_WEB_EXTERNAL_IMAGE_DIM, TextureAllocReason, TextureSlotAction, WebExternalCpuDrawPlan,
    WebExternalImageKind, WebGpuUploadPath, WebTextureSlot, clamp_web_external_size,
    effective_web_max_dim, plan_cpu_draw, plan_gpu_upload_path, plan_texture_slot,
    validate_web_external_size, validate_web_gpu_size,
};

use super::*;
use wasm_bindgen::{JsCast, JsValue};

enum ExternalHandle {
    VideoFrame(web_sys::VideoFrame),
    ImageBitmap(web_sys::ImageBitmap),
    HtmlCanvas(web_sys::HtmlCanvasElement),
    OffscreenCanvas(web_sys::OffscreenCanvas),
    HtmlVideo(web_sys::HtmlVideoElement),
}

struct OwnedExternalHandle {
    handle: Option<ExternalHandle>,
    close_on_drop: bool,
}

impl Drop for OwnedExternalHandle {
    fn drop(&mut self) {
        let Some(handle) = self.handle.take() else {
            return;
        };
        if self.close_on_drop {
            match &handle {
                ExternalHandle::VideoFrame(vf) => vf.close(),
                ExternalHandle::ImageBitmap(bmp) => bmp.close(),
                ExternalHandle::HtmlCanvas(_)
                | ExternalHandle::OffscreenCanvas(_)
                | ExternalHandle::HtmlVideo(_) => {}
            }
        }
        drop(handle);
    }
}

/// Safe RAII handle to a browser external image source (`VideoFrame`, `ImageBitmap`,
/// `HTMLCanvasElement`, `OffscreenCanvas`, or `HTMLVideoElement`) pushed onto [`NativeSurface`].
///
/// For WebCodecs [`web_sys::VideoFrame`], `.close()` runs automatically on `Drop` by default
/// (including on skipped frames, validation errors, `NativeSurface::clear`, and surface drop) so
/// fixed-size decoder pools never stall. Call [`Self::close_on_drop`] to override. Any
/// [`Self::on_release`] callback fires strictly after the JS handle has been closed and dropped.
pub struct WebExternalImage {
    // Field order matters: `source` closes/drops strictly before `release` fires `on_release`.
    source: OwnedExternalHandle,
    size: [u32; 2],
    kind: WebExternalImageKind,
    color: ColorInfo,
    hdr_peak_nits: Option<f32>,
    premultiplied_alpha: bool,
    flip_y: bool,
    release: Option<Arc<release::ReleaseGuard>>,
}

// SAFETY: browser `wasm32-unknown-unknown` without `atomics` executes on a single thread; all JS
// handle accesses, uploads, and drops occur on that thread.
#[cfg(not(target_feature = "atomics"))]
#[allow(unsafe_code)]
unsafe impl Send for WebExternalImage {}

// SAFETY: browser `wasm32-unknown-unknown` without `atomics` executes on a single thread; no
// concurrent cross-thread access to the JS handle can occur.
#[cfg(not(target_feature = "atomics"))]
#[allow(unsafe_code)]
unsafe impl Sync for WebExternalImage {}

impl std::fmt::Debug for WebExternalImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebExternalImage")
            .field("kind", &self.kind)
            .field("size", &self.size)
            .field("color", &self.color)
            .field("close_on_drop", &self.source.close_on_drop)
            .field("premultiplied_alpha", &self.premultiplied_alpha)
            .field("flip_y", &self.flip_y)
            .field("has_on_release", &self.release.is_some())
            .finish()
    }
}

fn video_frame_size(frame: &web_sys::VideoFrame) -> [u32; 2] {
    let dw = frame.display_width();
    let dh = frame.display_height();
    if dw > 0 && dh > 0 {
        [dw, dh]
    } else {
        [frame.coded_width(), frame.coded_height()]
    }
}

fn has_global_ctor(name: &str) -> bool {
    js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str(name))
        .is_ok_and(|ctor| ctor.is_function())
}

impl WebExternalImage {
    fn new_validated(handle: ExternalHandle, size: [u32; 2], kind: WebExternalImageKind) -> Self {
        Self {
            source: OwnedExternalHandle {
                handle: Some(handle),
                close_on_drop: kind.default_close_on_drop(),
            },
            size,
            kind,
            color: ColorInfo::default(),
            hdr_peak_nits: None,
            premultiplied_alpha: false,
            flip_y: false,
            release: None,
        }
    }

    /// Wraps a WebCodecs [`web_sys::VideoFrame`], validating its dimensions (`1..=8192`).
    ///
    /// By default [`Self::close_on_drop`] is `true`, so `VideoFrame::close()` runs automatically
    /// when Rune finishes with the frame (and immediately if dimension validation fails).
    pub fn from_video_frame(frame: web_sys::VideoFrame) -> Result<Self, String> {
        let size = video_frame_size(&frame);
        match validate_web_external_size(size) {
            Ok(valid) => Ok(Self::new_validated(
                ExternalHandle::VideoFrame(frame),
                valid,
                WebExternalImageKind::VideoFrame,
            )),
            Err(err) => {
                frame.close();
                Err(err)
            }
        }
    }

    /// Wraps a browser [`web_sys::ImageBitmap`], validating its dimensions (`1..=8192`).
    ///
    /// Defaults [`Self::close_on_drop`] to `false` so reusable bitmaps are not closed unless the
    /// caller opts in via `.close_on_drop(true)`.
    pub fn from_image_bitmap(bitmap: web_sys::ImageBitmap) -> Result<Self, String> {
        let size = validate_web_external_size([bitmap.width(), bitmap.height()])?;
        Ok(Self::new_validated(
            ExternalHandle::ImageBitmap(bitmap),
            size,
            WebExternalImageKind::ImageBitmap,
        ))
    }

    /// Wraps an on-screen [`web_sys::HtmlCanvasElement`], validating its backing dimensions
    /// (`1..=8192`).
    pub fn from_html_canvas(canvas: web_sys::HtmlCanvasElement) -> Result<Self, String> {
        let size = validate_web_external_size([canvas.width(), canvas.height()])?;
        Ok(Self::new_validated(
            ExternalHandle::HtmlCanvas(canvas),
            size,
            WebExternalImageKind::HtmlCanvas,
        ))
    }

    /// Wraps an [`web_sys::OffscreenCanvas`], validating its backing dimensions (`1..=8192`).
    pub fn from_offscreen_canvas(canvas: web_sys::OffscreenCanvas) -> Result<Self, String> {
        let size = validate_web_external_size([canvas.width(), canvas.height()])?;
        Ok(Self::new_validated(
            ExternalHandle::OffscreenCanvas(canvas),
            size,
            WebExternalImageKind::OffscreenCanvas,
        ))
    }

    /// Wraps a decoded [`web_sys::HtmlVideoElement`], verifying `readyState >= HAVE_CURRENT_DATA`
    /// and validating its video dimensions (`1..=8192`).
    pub fn from_html_video(video: web_sys::HtmlVideoElement) -> Result<Self, String> {
        if video.ready_state() < 2 {
            return Err("HTMLVideoElement frame is not yet decoded".into());
        }
        let size = validate_web_external_size([video.video_width(), video.video_height()])?;
        Ok(Self::new_validated(
            ExternalHandle::HtmlVideo(video),
            size,
            WebExternalImageKind::HtmlVideo,
        ))
    }

    /// Classifies an untyped JS [`js_sys::Object`] as a `VideoFrame`, `ImageBitmap`,
    /// `HTMLCanvasElement`, `OffscreenCanvas`, or `HTMLVideoElement` and validates its dimensions.
    pub fn from_js_object(object: js_sys::Object) -> Result<Self, String> {
        Self::from_js_value(JsValue::from(object))
    }

    /// Classifies an untyped [`wasm_bindgen::JsValue`] as a supported browser external image
    /// source and validates its dimensions (`1..=8192`).
    pub fn from_js_value(value: JsValue) -> Result<Self, String> {
        if value.is_null() || value.is_undefined() {
            return Err("web external image source must not be null or undefined".into());
        }
        let value = if has_global_ctor("VideoFrame") {
            match value.dyn_into::<web_sys::VideoFrame>() {
                Ok(vf) => return Self::from_video_frame(vf),
                Err(v) => v,
            }
        } else {
            value
        };
        let value = if has_global_ctor("ImageBitmap") {
            match value.dyn_into::<web_sys::ImageBitmap>() {
                Ok(bmp) => return Self::from_image_bitmap(bmp),
                Err(v) => v,
            }
        } else {
            value
        };
        let value = if has_global_ctor("HTMLCanvasElement") {
            match value.dyn_into::<web_sys::HtmlCanvasElement>() {
                Ok(canvas) => return Self::from_html_canvas(canvas),
                Err(v) => v,
            }
        } else {
            value
        };
        let value = if has_global_ctor("OffscreenCanvas") {
            match value.dyn_into::<web_sys::OffscreenCanvas>() {
                Ok(canvas) => return Self::from_offscreen_canvas(canvas),
                Err(v) => v,
            }
        } else {
            value
        };
        let value = if has_global_ctor("HTMLVideoElement") {
            match value.dyn_into::<web_sys::HtmlVideoElement>() {
                Ok(video) => return Self::from_html_video(video),
                Err(v) => v,
            }
        } else {
            value
        };
        drop(value);
        Err(
            "unsupported web external image source: expected VideoFrame, ImageBitmap, HTMLCanvasElement, OffscreenCanvas, or HTMLVideoElement"
                .into(),
        )
    }

    /// Controls whether `.close()` is called on `Drop` for closeable sources (`VideoFrame` and
    /// `ImageBitmap`). Ignored for canvas and video element handles.
    pub fn close_on_drop(mut self, close: bool) -> Self {
        self.source.close_on_drop = close && self.kind.supports_close();
        self
    }

    /// Overrides the frame's [`ColorInfo`] metadata.
    pub fn with_color(mut self, color: ColorInfo) -> Self {
        self.color = color;
        self
    }

    /// Attaches an explicit HDR content peak luminance in `cd/m²` (nits).
    pub fn with_hdr_peak_nits(mut self, peak_nits: f32) -> Self {
        self.hdr_peak_nits = Some(hdr::sanitize_peak_nits(peak_nits));
        self
    }

    /// Sets `premultiplied_alpha` passed to `CopyExternalImageDestInfo` during GPU upload
    /// (default `false`).
    pub fn with_premultiplied_alpha(mut self, premultiplied: bool) -> Self {
        self.premultiplied_alpha = premultiplied;
        self
    }

    /// Sets `flip_y` passed to `CopyExternalImageSourceInfo` during GPU upload (default `false`).
    pub fn with_flip_y(mut self, flip_y: bool) -> Self {
        self.flip_y = flip_y;
        self
    }

    /// Runs `f` once when Rune releases this handle (strictly after closing any owned
    /// `VideoFrame`/`ImageBitmap` and dropping the JS reference) — including on drop, validation
    /// error, import error, [`NativeSurface::clear`], or superseding push before draw.
    pub fn on_release(mut self, f: impl FnOnce() + Send + 'static) -> Self {
        release::replace(&mut self.release, f);
        self
    }

    pub(crate) fn set_release_guard(&mut self, guard: Arc<release::ReleaseGuard>) {
        if let Some(prev) = self.release.replace(guard) {
            release::disarm_if_unique(prev);
        }
    }

    /// Validated dimensions `[width, height]` captured when this handle was constructed.
    #[must_use]
    pub const fn size(&self) -> [u32; 2] {
        self.size
    }

    /// Source kind wrapped by this handle.
    #[must_use]
    pub const fn kind(&self) -> WebExternalImageKind {
        self.kind
    }

    /// Effective Rune [`Format`] for `Frame` / `ImportedSurface` (`Format::Bgra`, backed by
    /// `Rgba8Unorm` on `wasm32`).
    #[must_use]
    pub const fn format(&self) -> Format {
        Format::Bgra
    }

    /// Effective [`ColorInfo`] metadata for this frame.
    #[must_use]
    pub const fn color(&self) -> ColorInfo {
        self.color
    }

    /// Sanitized HDR content peak luminance in `cd/m²` (nits), if set.
    #[must_use]
    pub const fn hdr_peak_nits(&self) -> Option<f32> {
        self.hdr_peak_nits
    }

    /// Whether `.close()` will be invoked automatically when this handle drops.
    #[must_use]
    pub const fn is_close_on_drop(&self) -> bool {
        self.source.close_on_drop
    }

    /// Whether GPU upload requests premultiplied alpha.
    #[must_use]
    pub const fn premultiplied_alpha(&self) -> bool {
        self.premultiplied_alpha
    }

    /// Whether GPU upload vertically flips the source image.
    #[must_use]
    pub const fn flip_y(&self) -> bool {
        self.flip_y
    }

    /// Re-queries the live dimensions of the wrapped JS object so closed `VideoFrame`s, closed
    /// `ImageBitmap`s, or resized canvases are caught cleanly before GPU upload or 2D draw.
    pub fn current_size(&self) -> Result<[u32; 2], String> {
        let Some(handle) = self.source.handle.as_ref() else {
            return Err("web external image handle was already released".into());
        };
        let size = match handle {
            ExternalHandle::VideoFrame(vf) => video_frame_size(vf),
            ExternalHandle::ImageBitmap(bmp) => [bmp.width(), bmp.height()],
            ExternalHandle::HtmlCanvas(canvas) => [canvas.width(), canvas.height()],
            ExternalHandle::OffscreenCanvas(canvas) => [canvas.width(), canvas.height()],
            ExternalHandle::HtmlVideo(video) => {
                if video.ready_state() < 2 {
                    return Err("HTMLVideoElement frame is not yet decoded".into());
                }
                [video.video_width(), video.video_height()]
            }
        };
        validate_web_external_size(size)
    }

    pub(crate) fn to_wgpu_source(&self) -> Result<rune_gpu::ExternalImageSource, String> {
        let Some(handle) = self.source.handle.as_ref() else {
            return Err("web external image handle was already released".into());
        };
        Ok(match handle {
            ExternalHandle::VideoFrame(vf) => {
                rune_gpu::ExternalImageSource::VideoFrame(Clone::clone(vf))
            }
            ExternalHandle::ImageBitmap(bmp) => rune_gpu::ExternalImageSource::ImageBitmap(bmp.clone()),
            ExternalHandle::HtmlCanvas(canvas) => {
                rune_gpu::ExternalImageSource::HTMLCanvasElement(canvas.clone())
            }
            ExternalHandle::OffscreenCanvas(canvas) => {
                rune_gpu::ExternalImageSource::OffscreenCanvas(canvas.clone())
            }
            ExternalHandle::HtmlVideo(video) => {
                rune_gpu::ExternalImageSource::HTMLVideoElement(video.clone())
            }
        })
    }

    /// Draws this external image directly onto `ctx` at `(dx, dy, dw, dh)` via `drawImage` with
    /// zero WASM linear-memory copy.
    pub(crate) fn draw_raw_to_2d(
        &self,
        ctx: &web_sys::CanvasRenderingContext2d,
        dx: f64,
        dy: f64,
        dw: f64,
        dh: f64,
    ) -> Result<(), String> {
        let Some(handle) = self.source.handle.as_ref() else {
            return Err("web external image handle was already released".into());
        };
        let res = match handle {
            ExternalHandle::VideoFrame(vf) => {
                ctx.draw_image_with_video_frame_and_dw_and_dh(vf, dx, dy, dw, dh)
            }
            ExternalHandle::ImageBitmap(bmp) => {
                ctx.draw_image_with_image_bitmap_and_dw_and_dh(bmp, dx, dy, dw, dh)
            }
            ExternalHandle::HtmlCanvas(canvas) => {
                ctx.draw_image_with_html_canvas_element_and_dw_and_dh(canvas, dx, dy, dw, dh)
            }
            ExternalHandle::OffscreenCanvas(canvas) => {
                ctx.draw_image_with_offscreen_canvas_and_dw_and_dh(canvas, dx, dy, dw, dh)
            }
            ExternalHandle::HtmlVideo(video) => {
                ctx.draw_image_with_html_video_element_and_dw_and_dh(video, dx, dy, dw, dh)
            }
        };
        res.map_err(|err| format!("2D canvas drawImage({}) failed: {err:?}", self.kind.name()))
    }
}

/// Reusable hidden 2D `HTMLCanvasElement` used exclusively on WebGL2 when uploading `VideoFrame`,
/// `OffscreenCanvas`, or flipped/premultiplied `ImageBitmap` (where `wgpu`'s downlevel GLES
/// backend lacks direct `ExternalImageSource` support).
pub(crate) struct WebStagingCanvas {
    canvas: web_sys::HtmlCanvasElement,
    ctx: web_sys::CanvasRenderingContext2d,
    size: [u32; 2],
}

impl WebStagingCanvas {
    pub(crate) fn stage(
        slot: &mut Option<Self>,
        image: &WebExternalImage,
        size: [u32; 2],
    ) -> Result<web_sys::HtmlCanvasElement, String> {
        let staging = match slot {
            Some(existing) => existing,
            None => {
                let doc = web_sys::window()
                    .and_then(|w| w.document())
                    .ok_or_else(|| {
                        format!(
                            "WebGL2 upload of {} requires a DOM document for 2D canvas staging",
                            image.kind().name()
                        )
                    })?;
                let canvas: web_sys::HtmlCanvasElement = doc
                    .create_element("canvas")
                    .map_err(|e| format!("create WebGL2 staging canvas: {e:?}"))?
                    .dyn_into()
                    .map_err(|_| "created staging element is not an HTMLCanvasElement".to_owned())?;
                let ctx: web_sys::CanvasRenderingContext2d = canvas
                    .get_context("2d")
                    .map_err(|e| format!("getContext('2d') for staging canvas: {e:?}"))?
                    .ok_or_else(|| "2D context unavailable for WebGL2 staging canvas".to_owned())?
                    .dyn_into()
                    .map_err(|_| "staging context is not CanvasRenderingContext2d".to_owned())?;
                slot.insert(Self { canvas, ctx, size: [0, 0] })
            }
        };
        if staging.size != size {
            staging.canvas.set_width(size[0]);
            staging.canvas.set_height(size[1]);
            staging.size = size;
        } else {
            staging.ctx.clear_rect(0.0, 0.0, f64::from(size[0]), f64::from(size[1]));
        }
        image.draw_raw_to_2d(&staging.ctx, 0.0, 0.0, f64::from(size[0]), f64::from(size[1]))?;
        Ok(staging.canvas.clone())
    }
}

impl NativeSurface {
    /// Shows a browser external image (`VideoFrame`, `ImageBitmap`, `HTMLCanvasElement`,
    /// `OffscreenCanvas`, or `HTMLVideoElement`) with upright orientation, waking the window.
    pub fn push_web_external(
        &self,
        image: WebExternalImage,
        frame_id: u64,
    ) -> Result<(), String> {
        self.push_web_external_oriented(image, frame_id, Orient::UP)
    }

    /// Like [`Self::push_web_external`], turning or flipping the frame with `orient` while
    /// sampling. Placement uses `orient.upright(size)`; see [`Orient`].
    pub fn push_web_external_oriented(
        &self,
        image: WebExternalImage,
        frame_id: u64,
        orient: Orient,
    ) -> Result<(), String> {
        validate_orient(orient)?;
        let size = validate_web_external_size(image.size())?;
        let (format, color) = (image.format(), image.color());
        let hdr_peak_nits =
            gpu_frame::resolve_hdr_peak_nits(color.transfer, image.hdr_peak_nits(), || None);
        self.replace(Frame::from_source(
            frame_id,
            Source::WebExternal(image),
            size,
            format,
            color,
            hdr_peak_nits,
            orient,
            crate::frame::FrameStorageKind::Gpu,
        ));
        Ok(())
    }

    /// Draws this surface's latest web external or `<video>` frame directly onto a 2D fallback
    /// `CanvasRenderingContext2d` via `drawImage` with zero WASM linear-memory copy.
    ///
    /// Returns `Ok(true)` if a frame was drawn, `Ok(false)` if the surface has no frame or an
    /// empty placement/clip rectangle, or `Err(msg)` if the frame is unsupported on the 2D canvas
    /// software path or its source is no longer valid (also recorded in [`Self::last_error`]).
    #[doc(hidden)]
    pub fn draw_to_canvas_2d(
        &self,
        ctx: &web_sys::CanvasRenderingContext2d,
        draw: &SurfaceDraw,
    ) -> Result<bool, String> {
        let Some((frame, mirrored, _rev)) = self.latest_snapshot() else {
            return Ok(false);
        };
        let Some(plan) = plan_cpu_draw(
            frame.size,
            draw.rect,
            draw.clip,
            draw.fit,
            draw.place,
            draw.opacity,
            draw.filter,
            frame.orient,
            mirrored,
        ) else {
            return Ok(false);
        };

        let result = match &frame.source {
            Source::WebExternal(img) => match img.current_size() {
                Err(err) => Err(err),
                Ok(live) if live != frame.size => {
                    Err("web external image dimensions changed before 2D draw".into())
                }
                Ok(_) => draw_planned_2d(ctx, &plan, |ctx, sw, sh| {
                    if img.flip_y() {
                        ctx.scale(1.0, -1.0)
                            .map_err(|err| format!("2D canvas flip_y scale failed: {err:?}"))?;
                    }
                    img.draw_raw_to_2d(ctx, -sw * 0.5, -sh * 0.5, sw, sh)
                }),
            },
            Source::WebVideo(wv) => {
                let video = wv.video();
                if video.ready_state() < 2 {
                    Err("video frame is not yet decoded".into())
                } else {
                    draw_planned_2d(ctx, &plan, |ctx, sw, sh| {
                        ctx.draw_image_with_html_video_element_and_dw_and_dh(
                            video,
                            -sw * 0.5,
                            -sh * 0.5,
                            sw,
                            sh,
                        )
                        .map_err(|e| format!("2D canvas drawImage(HTMLVideoElement) failed: {e:?}"))
                    })
                }
            }
            Source::Bytes(_) | Source::MappedBytes(_) => {
                Err("CPU ByteFrame native surfaces require the GPU renderer on web".into())
            }
        };

        match result {
            Ok(()) => {
                self.set_error(None);
                Ok(true)
            }
            Err(err) => {
                self.set_error(Some(err.clone()));
                Err(err)
            }
        }
    }
}

fn draw_planned_2d(
    ctx: &web_sys::CanvasRenderingContext2d,
    plan: &WebExternalCpuDrawPlan,
    draw_fn: impl FnOnce(&web_sys::CanvasRenderingContext2d, f64, f64) -> Result<(), String>,
) -> Result<(), String> {
    ctx.save();
    ctx.begin_path();
    ctx.rect(plan.clip[0], plan.clip[1], plan.clip[2], plan.clip[3]);
    ctx.clip();
    ctx.set_global_alpha(plan.alpha);
    ctx.set_image_smoothing_enabled(plan.smoothing);
    let [a, b, c, d, e, f] = plan.transform;
    let res = ctx
        .transform(a, b, c, d, e, f)
        .map_err(|err| format!("2D canvas transform failed: {err:?}"))
        .and_then(|()| draw_fn(ctx, plan.src_size[0], plan.src_size[1]));
    ctx.restore();
    res
}