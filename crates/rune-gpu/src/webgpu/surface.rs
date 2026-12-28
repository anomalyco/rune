//! `GPUCanvasContext` surface wrapper supporting `HtmlCanvasElement` and `OffscreenCanvas`,
//! canvas resize on `configure()`, preferred canvas format + encoded extended-range `rgba16float`
//! tone mapping, and unscoped `getCurrentTexture()` acquisition so outer caller scopes and the
//! device's `uncapturederror` listener observe swapchain errors directly.

use core::cell::Cell;
use core::fmt;
use core::marker::PhantomData;

use js_sys::Array;
use wasm_bindgen::JsCast;

use crate::types::{
    CompositeAlphaMode, CreateSurfaceError, DeviceKey, DisplayHdrInfo, Features, PresentMode,
    SurfaceCapabilities, SurfaceColorSpaces, SurfaceConfiguration, SurfaceFormatCapabilities,
    SurfaceTarget, TextureFormat, TextureUsages, TextureViewDescriptor,
};

use super::bindings::{
    Gpu, GpuCanvasContext, get_string, js_error_message, js_obj, set_atom, set_cached_str,
    set_prop, set_u32,
};
use super::cache::{Atom, with_cached_str};
use super::device::{WebGpuAdapter, WebGpuDevice};
use super::resources::{WebGpuTexture, WebGpuTextureView};
use super::{
    AcquireExceptionStatus, canvas_dimension_updates, classify_acquire_exception,
    texture_format_to_webgpu, webgpu_alpha_mode, webgpu_color_space, webgpu_to_texture_format,
    webgpu_tone_mapping_mode,
};

/// Result of acquiring the next swapchain frame from [`WebGpuSurface::get_current_texture`].
#[derive(Debug)]
pub enum CurrentSurfaceTexture {
    Success(WebGpuSurfaceTexture),
    Suboptimal(WebGpuSurfaceTexture),
    Timeout,
    Occluded,
    Outdated,
    Lost,
    Validation,
}

/// Swapchain texture acquired for the current browser animation frame.
#[derive(Debug)]
pub struct WebGpuSurfaceTexture {
    pub texture: WebGpuTexture,
    pub suboptimal: bool,
}

impl PartialEq for WebGpuSurfaceTexture { fn eq(&self, o: &Self) -> bool { self.texture == o.texture && self.suboptimal == o.suboptimal } }
impl Eq for WebGpuSurfaceTexture {}
impl WebGpuSurfaceTexture {
    /// Returns a whole-image 2D [`WebGpuTextureView`] for this swapchain image and optional format
    /// override.
    #[inline]
    #[must_use]
    pub fn cached_view(&self, format: Option<TextureFormat>) -> WebGpuTextureView {
        self.texture.create_view(&TextureViewDescriptor {
            format: format.filter(|&f| f != self.texture.format()),
            ..Default::default()
        })
    }

    /// Browser WebGPU automatically presents the swapchain texture at the end of the animation task.
    #[inline]
    pub fn present(self) {}
}

enum SurfaceCanvas {
    Html(web_sys::HtmlCanvasElement),
    Offscreen(web_sys::OffscreenCanvas),
}

impl SurfaceCanvas {
    fn set_size(&self, width: u32, height: u32) {
        match self {
            Self::Html(c) => {
                let (update_w, update_h) = canvas_dimension_updates((c.width(), c.height()), (width, height));
                if update_w { c.set_width(width); }
                if update_h { c.set_height(height); }
            }
            Self::Offscreen(c) => {
                let (update_w, update_h) = canvas_dimension_updates((c.width(), c.height()), (width, height));
                if update_w { c.set_width(width); }
                if update_h { c.set_height(height); }
            }
        }
    }
}

struct ActiveSurfaceConfig {
    device: DeviceKey,
    config: SurfaceConfiguration,
}

impl ActiveSurfaceConfig {
    fn matches_non_size(&self, device: DeviceKey, config: &SurfaceConfiguration) -> bool {
        let SurfaceConfiguration {
            usage, format, color_space, width: _, height: _,
            present_mode, desired_maximum_frame_latency, alpha_mode, view_formats,
        } = config;
        self.device == device
            && self.config.usage == *usage
            && self.config.format == *format
            && self.config.color_space == *color_space
            && self.config.present_mode == *present_mode
            && self.config.desired_maximum_frame_latency == *desired_maximum_frame_latency
            && self.config.alpha_mode == *alpha_mode
            && self.config.view_formats == *view_formats
    }
}

/// Concrete `GPUCanvasContext` surface bound to an `HtmlCanvasElement` or `OffscreenCanvas`.
pub struct WebGpuSurface<'window> {
    gpu: Gpu,
    canvas: SurfaceCanvas,
    context: GpuCanvasContext,
    configured: Cell<Option<(TextureFormat, TextureUsages)>>,
    active_config: Cell<Option<ActiveSurfaceConfig>>,
    // Single-threaded browser surface (!Send/!Sync via wasm_bindgen handles and Cell).
    last_configure_error: Cell<Option<String>>,
    _marker: PhantomData<&'window ()>,
}

impl fmt::Debug for WebGpuSurface<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebGpuSurface")
            .field("configured", &self.configured.get().is_some())
            .finish()
    }
}

impl<'window> WebGpuSurface<'window> {
    /// Creates a WebGPU surface directly from an `HtmlCanvasElement`.
    pub fn from_canvas(
        gpu: Gpu,
        canvas: web_sys::HtmlCanvasElement,
    ) -> Result<Self, CreateSurfaceError> {
        let ctx_val = canvas
            .get_context("webgpu")
            .map_err(|err| {
                CreateSurfaceError::from_message(format!(
                    "canvas.getContext(\"webgpu\") threw: {}",
                    js_error_message(&err)
                ))
            })?
            .ok_or_else(|| {
                CreateSurfaceError::from_message("canvas.getContext(\"webgpu\") returned null")
            })?;
        Ok(Self::from_context(gpu, SurfaceCanvas::Html(canvas), ctx_val.unchecked_into()))
    }

    /// Creates a WebGPU surface directly from an `OffscreenCanvas`.
    pub fn from_offscreen_canvas(
        gpu: Gpu,
        canvas: web_sys::OffscreenCanvas,
    ) -> Result<Self, CreateSurfaceError> {
        let ctx_val = canvas
            .get_context("webgpu")
            .map_err(|err| {
                CreateSurfaceError::from_message(format!(
                    "OffscreenCanvas.getContext(\"webgpu\") threw: {}",
                    js_error_message(&err)
                ))
            })?
            .ok_or_else(|| {
                CreateSurfaceError::from_message(
                    "OffscreenCanvas.getContext(\"webgpu\") returned null",
                )
            })?;
        Ok(Self::from_context(gpu, SurfaceCanvas::Offscreen(canvas), ctx_val.unchecked_into()))
    }

    pub(crate) fn from_target(
        gpu: Gpu,
        target: SurfaceTarget<'window>,
    ) -> Result<Self, CreateSurfaceError> {
        match target {
            SurfaceTarget::Canvas(canvas) => Self::from_canvas(gpu, canvas),
            SurfaceTarget::OffscreenCanvas(canvas) => Self::from_offscreen_canvas(gpu, canvas),
            _ => Err(CreateSurfaceError::from_message(
                "direct-webgpu surface requires SurfaceTarget::Canvas or SurfaceTarget::OffscreenCanvas",
            )),
        }
    }

    fn from_context(gpu: Gpu, canvas: SurfaceCanvas, context: GpuCanvasContext) -> Self {
        Self {
            gpu,
            canvas,
            context,
            configured: Cell::new(None),
            active_config: Cell::new(None),
            last_configure_error: Cell::new(None),
            _marker: PhantomData,
        }
    }

    /// Queries preferred and supported WebGPU canvas formats, encoded HDR color spaces, and alpha modes.
    #[must_use]
    pub fn get_capabilities(&self, adapter: &WebGpuAdapter) -> SurfaceCapabilities {
        let preferred_name = self.gpu.get_preferred_canvas_format();
        let preferred =
            webgpu_to_texture_format(&preferred_name).unwrap_or(TextureFormat::Bgra8Unorm);
        let alternate = match preferred {
            TextureFormat::Bgra8Unorm => TextureFormat::Rgba8Unorm,
            _ => TextureFormat::Bgra8Unorm,
        };

        // WebGPU has no linear canvas color space: fp16 + "extended" tone mapping holds encoded
        // extended-range values (`EXTENDED_SRGB` and `EXTENDED_DISPLAY_P3`), not `EXTENDED_SRGB_LINEAR`
        // (matching `vendor/wgpu/src/backend/webgpu.rs`).
        let formats = vec![preferred, alternate, TextureFormat::Rgba16Float];
        let sdr_spaces = SurfaceColorSpaces::SRGB | SurfaceColorSpaces::DISPLAY_P3;
        let hdr_spaces =
            sdr_spaces | SurfaceColorSpaces::EXTENDED_SRGB | SurfaceColorSpaces::EXTENDED_DISPLAY_P3;
        let format_capabilities = vec![
            SurfaceFormatCapabilities { format: preferred, color_spaces: sdr_spaces },
            SurfaceFormatCapabilities { format: alternate, color_spaces: sdr_spaces },
            SurfaceFormatCapabilities { format: TextureFormat::Rgba16Float, color_spaces: hdr_spaces },
        ];

        let mut usages = TextureUsages::RENDER_ATTACHMENT
            | TextureUsages::COPY_SRC
            | TextureUsages::COPY_DST
            | TextureUsages::TEXTURE_BINDING;
        if adapter.features().contains(Features::BGRA8UNORM_STORAGE)
            || preferred != TextureFormat::Bgra8Unorm
        {
            usages |= TextureUsages::STORAGE_BINDING;
        }

        SurfaceCapabilities {
            formats,
            format_capabilities,
            present_modes: vec![PresentMode::Fifo],
            alpha_modes: vec![CompositeAlphaMode::Opaque, CompositeAlphaMode::PreMultiplied],
            usages,
        }
    }

    #[must_use]
    pub fn get_default_config(
        &self,
        adapter: &WebGpuAdapter,
        width: u32,
        height: u32,
    ) -> Option<SurfaceConfiguration> {
        let caps = self.get_capabilities(adapter);
        let format = *caps.formats.first()?;
        Some(SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: crate::types::SurfaceColorSpace::Auto,
            width: width.max(1),
            height: height.max(1),
            present_mode: PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: CompositeAlphaMode::Opaque,
            view_formats: Vec::new(),
        })
    }

    /// Resizes the backing canvas to `config.width x config.height` and configures `GPUCanvasContext`.
    /// If `ctx.configure(...)` throws, marks the surface unconfigured and records the exception for `take_configure_error`.
    pub fn configure(&self, device: &WebGpuDevice, config: &SurfaceConfiguration) {
        self.last_configure_error.set(None);
        let device_key = device.key();
        let lost = device.is_lost();
        if let Some(mut active) = self.active_config.take()
            && !lost
            && config.width > 0
            && config.height > 0
            && active.matches_non_size(device_key, config)
        {
            // Always reconcile against live canvas dimensions (skipping unchanged axes inside
            // `set_size`) so external JS backing-store mutations are restored without calling
            // `GPUCanvasContext.configure`.
            self.canvas.set_size(config.width, config.height);
            active.config.width = config.width;
            active.config.height = config.height;
            self.active_config.set(Some(active));
            return;
        }
        self.canvas.set_size(config.width, config.height);

        let js_cfg = js_obj();
        set_prop(&js_cfg, Atom::Device, device.as_js_value());
        if let Some(fmt) = texture_format_to_webgpu(config.format) {
            set_cached_str(&js_cfg, Atom::Format, fmt);
        }
        set_u32(&js_cfg, Atom::Usage, config.usage.bits());
        set_cached_str(&js_cfg, Atom::AlphaMode, webgpu_alpha_mode(config.alpha_mode));
        set_cached_str(&js_cfg, Atom::ColorSpace, webgpu_color_space(config.color_space));

        if webgpu_tone_mapping_mode(config.format, config.color_space) == "extended" {
            let tm = js_obj();
            set_atom(&tm, Atom::Mode, Atom::Extended);
            set_prop(&js_cfg, Atom::ToneMapping, tm.as_ref());
        }

        if !config.view_formats.is_empty() {
            let views = Array::new();
            for &vf in &config.view_formats {
                if let Some(name) = texture_format_to_webgpu(vf) {
                    with_cached_str(name, |v| { views.push(v); });
                }
            }
            set_prop(&js_cfg, Atom::ViewFormats, views.as_ref());
        }

        match self.context.configure(&js_cfg) {
            Ok(()) => {
                self.configured.set(Some((config.format, config.usage)));
                if !lost && !device.is_lost() && config.width > 0 && config.height > 0 {
                    self.active_config.set(Some(ActiveSurfaceConfig {
                        device: device_key,
                        config: config.clone(),
                    }));
                }
            }
            Err(err) => {
                self.configured.set(None);
                self.active_config.set(None);
                self.last_configure_error.set(Some(js_error_message(&err)));
            }
        }
    }

    /// Browser WebGPU does not expose synchronous display HDR metadata on `GPUCanvasContext`.
    #[must_use]
    pub fn display_hdr_info(&self, _adapter: &WebGpuAdapter) -> DisplayHdrInfo {
        DisplayHdrInfo::default()
    }

    /// Unconfigures the `GPUCanvasContext` and releases its swapchain association.
    pub fn unconfigure(&self) {
        let _unconfigured = self.context.unconfigure();
        self.configured.set(None);
        self.active_config.set(None);
        self.last_configure_error.set(None);
    }

    /// Takes the JS exception message from a synchronous `GPUCanvasContext.configure` throw,
    /// returning `None` when the latest configure succeeded or none ran since the last call.
    #[doc(hidden)]
    #[must_use]
    pub fn take_configure_error(&self) -> Option<String> {
        self.last_configure_error.take()
    }

    #[must_use]
    pub const fn take_present_uncommitted(&self) -> bool { false }

    /// Acquires the current frame's swapchain texture directly without pushing per-frame
    /// browser error scopes, allowing post-configure caller scopes (such as `acquire_texture`)
    /// and the device's `uncapturederror` listener to observe swapchain errors.
    #[must_use]
    pub fn get_current_texture(&self) -> CurrentSurfaceTexture {
        let Some((format, usage)) = self.configured.get() else {
            return CurrentSurfaceTexture::Lost;
        };

        match self.context.get_current_texture() {
            Ok(raw_tex) => {
                let texture = WebGpuTexture::from_raw(raw_tex, format, usage);
                CurrentSurfaceTexture::Success(WebGpuSurfaceTexture {
                    texture,
                    suboptimal: false,
                })
            }
            Err(err) => {
                self.active_config.set(None);
                let name = get_string(&err, Atom::Name);
                let msg = get_string(&err, Atom::Message).unwrap_or_else(|| js_error_message(&err));
                match classify_acquire_exception(name.as_deref(), Some(msg.as_str())) {
                    AcquireExceptionStatus::Outdated => CurrentSurfaceTexture::Outdated,
                    AcquireExceptionStatus::Lost => CurrentSurfaceTexture::Lost,
                }
            }
        }
    }
}