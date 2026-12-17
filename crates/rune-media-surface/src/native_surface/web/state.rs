//! Pure cross-platform validation, texture-slot reallocation state machine, GPU upload planning,
//! and 2D canvas placement math for browser external images pushed onto [`NativeSurface`](crate::native_surface::NativeSurface).
//!
//! Kept free of `wasm-bindgen` / `web-sys` imports so all invariants compile and run in native
//! unit tests across every target.

use crate::native_surface::{ImageFilter, Orient, SurfaceFit, SurfacePlace};

/// Safe upper bound (in pixels) enforced on each side of a browser external image
/// (`VideoFrame`, `ImageBitmap`, `HTMLCanvasElement`, `OffscreenCanvas`, `HTMLVideoElement`)
/// before allocating any GPU texture or 2D staging canvas.
pub const MAX_WEB_EXTERNAL_IMAGE_DIM: u32 = 8192;

/// Browser external image source kind accepted by [`NativeSurface`](crate::native_surface::NativeSurface)
/// on `wasm32`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WebExternalImageKind {
    /// WebCodecs `VideoFrame`.
    VideoFrame,
    /// Decoded `ImageBitmap`.
    ImageBitmap,
    /// On-screen `<canvas>` (`HTMLCanvasElement`).
    HtmlCanvas,
    /// Off-screen `OffscreenCanvas`.
    OffscreenCanvas,
    /// Browser `<video>` (`HTMLVideoElement`).
    HtmlVideo,
}

impl WebExternalImageKind {
    /// Human-readable JS interface name for diagnostics and error messages.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::VideoFrame => "VideoFrame",
            Self::ImageBitmap => "ImageBitmap",
            Self::HtmlCanvas => "HTMLCanvasElement",
            Self::OffscreenCanvas => "OffscreenCanvas",
            Self::HtmlVideo => "HTMLVideoElement",
        }
    }

    /// Whether Rune calls `.close()` on `Drop` by default for this source kind.
    ///
    /// WebCodecs `VideoFrame` instances hold scarce hardware decoder pool slots and leak GPU
    /// memory if not closed promptly, so they auto-close by default. Callers can override this
    /// behavior via `WebExternalImage::close_on_drop`.
    #[must_use]
    pub const fn default_close_on_drop(self) -> bool {
        matches!(self, Self::VideoFrame)
    }

    /// Whether the browser interface exposes a `.close()` method.
    #[must_use]
    pub const fn supports_close(self) -> bool {
        matches!(self, Self::VideoFrame | Self::ImageBitmap)
    }

    /// Whether `wgpu`'s WebGL2 (`wgpu-hal/gles`) backend can copy this source directly via
    /// `Queue::copy_external_image_to_texture` without staging through a 2D canvas (when neither
    /// `flip_y` nor `premultiplied_alpha` is requested for `ImageBitmap`).
    ///
    /// In `wgpu-hal/gles`, `OffscreenCanvas` hits `unreachable!()` and `VideoFrame` requires
    /// unstable `glow` bindings; on downlevel WebGL2, `ImageBitmap` also rejects `flip_y` and
    /// `premultiplied_alpha`. Those uploads stage through a reusable 2D `HTMLCanvasElement` on
    /// WebGL2 instead of failing, panicking, or copying pixels through WASM linear memory.
    #[must_use]
    pub const fn supports_direct_webgl2_copy(self) -> bool {
        matches!(self, Self::ImageBitmap | Self::HtmlCanvas | Self::HtmlVideo)
    }

    /// Whether WebGPU's `GPUQueue.copyExternalImageToTexture` accepts this source directly.
    #[must_use]
    pub const fn supports_webgpu_copy(self) -> bool {
        true
    }

    /// Whether HTML Canvas 2D `CanvasRenderingContext2d.drawImage` accepts this source directly.
    #[must_use]
    pub const fn supports_cpu_canvas_draw(self) -> bool {
        true
    }
}

/// GPU upload strategy chosen for a [`WebExternalImageKind`] on the active web backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebGpuUploadPath {
    /// Upload directly via `rune_gpu::Queue::copy_external_image_to_texture`.
    DirectCopy,
    /// Blit onto a reusable hidden `HTMLCanvasElement` via `drawImage` and upload that canvas via
    /// `Queue::copy_external_image_to_texture` (zero WASM linear-memory copy).
    StageVia2dCanvas,
}

/// Selects the legal zero-WASM-copy GPU upload path for `kind` on WebGPU (`is_webgpu = true`) or
/// WebGL2 (`is_webgpu = false`), accounting for `flip_y` and `premultiplied_alpha`.
///
/// On WebGL2 (`wgpu`'s downlevel GLES backend), `ImageBitmap` uploads with `flip_y` or
/// `premultiplied_alpha` enabled cannot be copied directly because WebGL2 ignores
/// `UNPACK_FLIP_Y_WEBGL` and `UNPACK_PREMULTIPLY_ALPHA_WEBGL` for `ImageBitmap`; those route
/// through the reusable 2D staging canvas instead.
#[must_use]
pub const fn plan_gpu_upload_path(
    kind: WebExternalImageKind,
    is_webgpu: bool,
    flip_y: bool,
    premultiplied_alpha: bool,
) -> WebGpuUploadPath {
    if is_webgpu {
        return WebGpuUploadPath::DirectCopy;
    }
    if matches!(kind, WebExternalImageKind::ImageBitmap) && (flip_y || premultiplied_alpha) {
        return WebGpuUploadPath::StageVia2dCanvas;
    }
    if kind.supports_direct_webgl2_copy() {
        WebGpuUploadPath::DirectCopy
    } else {
        WebGpuUploadPath::StageVia2dCanvas
    }
}

/// Effective maximum 2D texture dimension enforced for web external images:
/// `min(max_texture_dimension_2d, MAX_WEB_EXTERNAL_IMAGE_DIM)`.
#[must_use]
pub const fn effective_web_max_dim(max_texture_dimension_2d: u32) -> u32 {
    if max_texture_dimension_2d < MAX_WEB_EXTERNAL_IMAGE_DIM {
        max_texture_dimension_2d
    } else {
        MAX_WEB_EXTERNAL_IMAGE_DIM
    }
}

/// Validates external image dimensions `[width, height]` against `1..=MAX_WEB_EXTERNAL_IMAGE_DIM`.
pub fn validate_web_external_size(size: [u32; 2]) -> Result<[u32; 2], String> {
    let [width, height] = size;
    if width == 0 || height == 0 {
        return Err("web external image dimensions must be non-zero".into());
    }
    if width > MAX_WEB_EXTERNAL_IMAGE_DIM || height > MAX_WEB_EXTERNAL_IMAGE_DIM {
        return Err(format!(
            "web external image dimensions {width}x{height} exceed safe limit {MAX_WEB_EXTERNAL_IMAGE_DIM}"
        ));
    }
    Ok(size)
}

/// Validates external image dimensions `[width, height]` against both
/// [`MAX_WEB_EXTERNAL_IMAGE_DIM`] and the active GPU device's `max_texture_dimension_2d` before
/// allocating any backing `rune_gpu::Texture`.
pub fn validate_web_gpu_size(
    size: [u32; 2],
    max_texture_dimension_2d: u32,
) -> Result<[u32; 2], String> {
    let [width, height] = validate_web_external_size(size)?;
    let limit = effective_web_max_dim(max_texture_dimension_2d);
    if limit == 0 {
        return Err("GPU device reported zero max_texture_dimension_2d".into());
    }
    if width > limit || height > limit {
        return Err(format!(
            "web external image dimensions {width}x{height} exceed GPU texture limit {limit}"
        ));
    }
    Ok(size)
}

/// Clamps non-zero `size` into `1..=effective_web_max_dim(max_texture_dimension_2d)`, returning
/// `None` if either input side or the effective device limit is zero.
#[must_use]
pub const fn clamp_web_external_size(
    size: [u32; 2],
    max_texture_dimension_2d: u32,
) -> Option<[u32; 2]> {
    let limit = effective_web_max_dim(max_texture_dimension_2d);
    if size[0] == 0 || size[1] == 0 || limit == 0 {
        return None;
    }
    let w = if size[0] > limit { limit } else { size[0] };
    let h = if size[1] > limit { limit } else { size[1] };
    Some([w, h])
}

/// Reason a backing `rune_gpu::Texture` could not be reused and must be allocated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextureAllocReason {
    /// First external frame imported for this surface (or after reset/clear).
    Initial,
    /// Incoming frame dimensions changed from `from` to `to`.
    SizeChanged { from: [u32; 2], to: [u32; 2] },
    /// Previous cached texture was handed to an external compositor via `SurfaceImporter::import`,
    /// so overwriting it in place would mutate a live snapshot.
    ExportedSnapshot,
    /// Previous cached entry came from a non-web-external source (for example `ByteFrame`).
    SourceKindChanged,
}

/// Action returned by [`plan_texture_slot`] / [`WebTextureSlot::transition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextureSlotAction {
    /// Reuse the existing backing `Rgba8Unorm` texture in place.
    Reuse { size: [u32; 2] },
    /// Allocate a fresh `Rgba8Unorm` texture of `size` and drop any prior texture.
    Allocate {
        size: [u32; 2],
        reason: TextureAllocReason,
    },
}

/// Plans whether a web external frame of `next_size` can reuse the surface's cached GPU texture
/// or must allocate a new one, enforcing safe dimension limits before any allocation.
pub fn plan_texture_slot(
    existing_size: Option<[u32; 2]>,
    existing_exported: bool,
    existing_is_web_external: bool,
    next_size: [u32; 2],
    max_texture_dimension_2d: u32,
) -> Result<TextureSlotAction, String> {
    let size = validate_web_gpu_size(next_size, max_texture_dimension_2d)?;
    let Some(prev) = existing_size else {
        return Ok(TextureSlotAction::Allocate {
            size,
            reason: TextureAllocReason::Initial,
        });
    };
    if !existing_is_web_external {
        return Ok(TextureSlotAction::Allocate {
            size,
            reason: TextureAllocReason::SourceKindChanged,
        });
    }
    if existing_exported {
        return Ok(TextureSlotAction::Allocate {
            size,
            reason: TextureAllocReason::ExportedSnapshot,
        });
    }
    if prev == size {
        Ok(TextureSlotAction::Reuse { size })
    } else {
        Ok(TextureSlotAction::Allocate {
            size,
            reason: TextureAllocReason::SizeChanged { from: prev, to: size },
        })
    }
}

/// Per-surface backing-texture reallocation state machine for web external images.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WebTextureSlot {
    size: Option<[u32; 2]>,
    allocations: u64,
    reuses: u64,
}

impl WebTextureSlot {
    /// Creates an empty slot with no allocated texture.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            size: None,
            allocations: 0,
            reuses: 0,
        }
    }

    /// Advances the slot for an incoming frame of `next_size`.
    ///
    /// On dimension-limit failure, leaves the existing slot state untouched so an invalid frame
    /// never corrupts or frees a valid cached texture.
    pub fn transition(
        &mut self,
        next_size: [u32; 2],
        exported: bool,
        source_matches: bool,
        max_texture_dimension_2d: u32,
    ) -> Result<TextureSlotAction, String> {
        let action = plan_texture_slot(
            self.size,
            exported,
            source_matches,
            next_size,
            max_texture_dimension_2d,
        )?;
        match action {
            TextureSlotAction::Reuse { size } => {
                self.size = Some(size);
                self.reuses = self.reuses.saturating_add(1);
            }
            TextureSlotAction::Allocate { size, .. } => {
                self.size = Some(size);
                self.allocations = self.allocations.saturating_add(1);
            }
        }
        Ok(action)
    }

    /// Resets the active texture size (for example after `NativeSurface::clear` or device loss).
    pub fn reset(&mut self) {
        self.size = None;
    }

    /// Current allocated texture dimensions, if any.
    #[must_use]
    pub const fn current_size(&self) -> Option<[u32; 2]> {
        self.size
    }

    /// Total number of texture allocations performed by this slot.
    #[must_use]
    pub const fn allocations(&self) -> u64 {
        self.allocations
    }

    /// Total number of in-place texture reuses performed by this slot.
    #[must_use]
    pub const fn reuses(&self) -> u64 {
        self.reuses
    }
}

/// Planned 2D canvas draw parameters for compositing a web external frame onto the CPU fallback
/// `CanvasRenderingContext2d` via `drawImage`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WebExternalCpuDrawPlan {
    /// Clipped visible rectangle `[x, y, w, h]` in canvas device pixels.
    pub clip: [f64; 4],
    /// 2D affine matrix `[a, b, c, d, e, f]` mapping centred buffer coordinates
    /// `[-sw/2..sw/2] x [-sh/2..sh/2]` into canvas device pixels with `Orient` and `mirrored`.
    pub transform: [f64; 6],
    /// Source dimensions `[sw, sh]` in pixels.
    pub src_size: [f64; 2],
    /// Effective opacity in `0.0..=1.0`.
    pub alpha: f64,
    /// Whether bilinear smoothing is enabled (`ImageFilter::Linear`).
    pub smoothing: bool,
}

/// Computes the clipped 2D canvas transform for drawing a `frame_size` buffer into `draw_rect`
/// (`[x, y, w, h]`) constrained by `draw_clip` (`[x0, y0, x1, y1]`).
///
/// Returns `None` when the frame has invalid dimensions, `draw_rect` or `draw_clip` contains
/// non-finite coordinates, the draw/clip intersection is empty, or the effective opacity
/// magnitude (`opacity.abs()`, preserving the sign-bit invert flag set by
/// `SurfaceDraw::with_invert_colors`) is non-finite or zero.
#[allow(dead_code)]
#[must_use]
pub fn plan_cpu_draw(
    frame_size: [u32; 2],
    draw_rect: [f32; 4],
    draw_clip: [f32; 4],
    fit: SurfaceFit,
    place: SurfacePlace,
    opacity: f32,
    filter: ImageFilter,
    orient: Orient,
    mirrored: bool,
) -> Option<WebExternalCpuDrawPlan> {
    if frame_size[0] == 0 || frame_size[1] == 0 || !orient.is_valid() {
        return None;
    }
    let alpha = opacity.abs();
    if !alpha.is_finite() || alpha <= 0.0 {
        return None;
    }
    let [rx, ry, rw, rh] = draw_rect;
    if !rx.is_finite() || !ry.is_finite() || !rw.is_finite() || !rh.is_finite() || rw <= 0.0 || rh <= 0.0 {
        return None;
    }
    if !draw_clip.iter().all(|v| v.is_finite()) {
        return None;
    }
    let clip_x0 = f64::from(rx).max(f64::from(draw_clip[0]));
    let clip_y0 = f64::from(ry).max(f64::from(draw_clip[1]));
    let clip_x1 = (f64::from(rx) + f64::from(rw)).min(f64::from(draw_clip[2]));
    let clip_y1 = (f64::from(ry) + f64::from(rh)).min(f64::from(draw_clip[3]));
    let clip_w = clip_x1 - clip_x0;
    let clip_h = clip_y1 - clip_y0;
    if !clip_w.is_finite() || !clip_h.is_finite() || clip_w <= 0.0 || clip_h <= 0.0 {
        return None;
    }

    let upright = orient.upright(frame_size);
    let (placed, crop) = fit.placement(place, [rw, rh], (upright[0], upright[1]))?;
    let span_u = f64::from(crop[2] - crop[0]);
    let span_v = f64::from(crop[3] - crop[1]);
    if span_u <= 1e-6 || span_v <= 1e-6 {
        return None;
    }
    let full_w = f64::from(placed[2]) / span_u;
    let full_h = f64::from(placed[3]) / span_v;
    let full_x = f64::from(rx) + f64::from(placed[0]) - f64::from(crop[0]) * full_w;
    let full_y = f64::from(ry) + f64::from(placed[1]) - f64::from(crop[1]) * full_h;

    let sw = f64::from(frame_size[0]);
    let sh = f64::from(frame_size[1]);
    let upright_w = f64::from(upright[0]);
    let upright_h = f64::from(upright[1]);
    let sx = full_w / upright_w;
    let sy = full_h / upright_h;
    let mx = if mirrored { -1.0 } else { 1.0 };
    let m = orient.0;
    let a = mx * f64::from(m[0]) * sx;
    let b = f64::from(m[1]) * sy;
    let c = mx * f64::from(m[2]) * sx;
    let d = f64::from(m[3]) * sy;
    let e = full_x + full_w * 0.5;
    let f = full_y + full_h * 0.5;

    Some(WebExternalCpuDrawPlan {
        clip: [clip_x0, clip_y0, clip_w, clip_h],
        transform: [a, b, c, d, e, f],
        src_size: [sw, sh],
        alpha: f64::from(alpha.clamp(0.0, 1.0)),
        smoothing: matches!(filter, ImageFilter::Linear),
    })
}