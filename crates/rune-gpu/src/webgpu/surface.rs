//! `GPUCanvasContext` surface wrapper supporting `HtmlCanvasElement` and `OffscreenCanvas`,
//! preferred canvas format + `rgba16float` HDR extended tone-mapping, and error-scope-isolated
//! `getCurrentTexture()` acquisition.

use core::cell::RefCell;
use core::fmt;
use core::marker::PhantomData;

use js_sys::Array;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::types::{
    CompositeAlphaMode, CreateSurfaceError, ErrorFilter, Features, PresentMode,
    SurfaceCapabilities, SurfaceColorSpaces, SurfaceConfiguration, SurfaceFormatCapabilities,
    SurfaceTarget, TextureFormat, TextureUsages,
};

use super::bindings::{Gpu, GpuCanvasContext, js_error_message, js_obj, set_prop, set_str, set_u32};
use super::device::{WebGpuAdapter, WebGpuDevice};
use super::resources::WebGpuTexture;
use super::{
    texture_format_to_webgpu, webgpu_alpha_mode, webgpu_color_space, webgpu_to_texture_format,
    webgpu_tone_mapping_mode,
};

/// Result of acquiring the next swapchain frame from [`WebGpuSurface::get_current_texture`],
/// matching `wgpu::CurrentSurfaceTexture`.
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

impl WebGpuSurfaceTexture {
    /// Finishes the frame; browser WebGPU automatically presents the swapchain texture at the end
    /// of the current animation frame task.
    #[inline]
    pub fn present(self) {}
}

/// Concrete `GPUCanvasContext` surface bound to an `HtmlCanvasElement` or `OffscreenCanvas`.
pub struct WebGpuSurface<'window> {
    gpu: Gpu,
    context: GpuCanvasContext,
    config: RefCell<Option<SurfaceConfiguration>>,
    device: RefCell<Option<WebGpuDevice>>,
    _marker: PhantomData<&'window ()>,
}

impl fmt::Debug for WebGpuSurface<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebGpuSurface")
            .field("configured", &self.config.borrow().is_some())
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
        Ok(Self::from_context(gpu, ctx_val.unchecked_into()))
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
        Ok(Self::from_context(gpu, ctx_val.unchecked_into()))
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

    fn from_context(gpu: Gpu, context: GpuCanvasContext) -> Self {
        Self {
            gpu,
            context,
            config: RefCell::new(None),
            device: RefCell::new(None),
            _marker: PhantomData,
        }
    }

    /// Queries preferred and supported WebGPU canvas formats, HDR color spaces, and alpha modes.
    #[must_use]
    pub fn get_capabilities(&self, adapter: &WebGpuAdapter) -> SurfaceCapabilities {
        let preferred_name = self.gpu.get_preferred_canvas_format();
        let preferred =
            webgpu_to_texture_format(&preferred_name).unwrap_or(TextureFormat::Bgra8Unorm);
        let alternate = match preferred {
            TextureFormat::Bgra8Unorm => TextureFormat::Rgba8Unorm,
            _ => TextureFormat::Bgra8Unorm,
        };

        let formats = vec![preferred, alternate, TextureFormat::Rgba16Float];
        let sdr_spaces = SurfaceColorSpaces::SRGB | SurfaceColorSpaces::DISPLAY_P3;
        let hdr_spaces = sdr_spaces
            | SurfaceColorSpaces::EXTENDED_SRGB_LINEAR
            | SurfaceColorSpaces::EXTENDED_SRGB
            | SurfaceColorSpaces::EXTENDED_DISPLAY_P3;
        let format_capabilities = vec![
            SurfaceFormatCapabilities {
                format: preferred,
                color_spaces: sdr_spaces,
            },
            SurfaceFormatCapabilities {
                format: alternate,
                color_spaces: sdr_spaces,
            },
            SurfaceFormatCapabilities {
                format: TextureFormat::Rgba16Float,
                color_spaces: hdr_spaces,
            },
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
            alpha_modes: vec![
                CompositeAlphaMode::Opaque,
                CompositeAlphaMode::PreMultiplied,
            ],
            usages,
        }
    }

    /// Builds a default [`SurfaceConfiguration`] for `width x height`.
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

    /// Configures `GPUCanvasContext` with format, alpha mode, view formats, color space, and
    /// extended HDR tone-mapping when `Rgba16Float` or an HDR color space is active.
    pub fn configure(&self, device: &WebGpuDevice, config: &SurfaceConfiguration) {
        let js_cfg = js_obj();
        set_prop(&js_cfg, "device", device.as_js_value());
        if let Some(fmt) = texture_format_to_webgpu(config.format) {
            set_str(&js_cfg, "format", fmt);
        }
        set_u32(&js_cfg, "usage", config.usage.bits());
        set_str(&js_cfg, "alphaMode", webgpu_alpha_mode(config.alpha_mode));
        set_str(
            &js_cfg,
            "colorSpace",
            webgpu_color_space(config.color_space),
        );

        let tone_mode = webgpu_tone_mapping_mode(config.format, config.color_space);
        if tone_mode == "extended" {
            let tm = js_obj();
            set_str(&tm, "mode", "extended");
            set_prop(&js_cfg, "toneMapping", tm.as_ref());
        }

        if !config.view_formats.is_empty() {
            let views = Array::new();
            for &vf in &config.view_formats {
                if let Some(name) = texture_format_to_webgpu(vf) {
                    views.push(&JsValue::from_str(name));
                }
            }
            set_prop(&js_cfg, "viewFormats", views.as_ref());
        }

        let _configured = self.context.configure(&js_cfg);
        *self.config.borrow_mut() = Some(config.clone());
        *self.device.borrow_mut() = Some(device.clone());
    }

    /// Unconfigures the `GPUCanvasContext` and releases its swapchain association.
    pub fn unconfigure(&self) {
        self.context.unconfigure();
        *self.config.borrow_mut() = None;
    }

    /// Acquires the current frame's swapchain texture wrapped inside browser error scopes so
    /// Dawn/Vulkan `SwapchainError`s stay isolated from unrelated device scopes.
    #[must_use]
    pub fn get_current_texture(&self) -> CurrentSurfaceTexture {
        let cfg = self.config.borrow().clone();
        let dev = self.device.borrow().clone();
        let Some(cfg) = cfg else {
            return CurrentSurfaceTexture::Lost;
        };

        // Wrap `getCurrentTexture()` in WebGPU error scopes when a configured device is known so
        // transient Dawn/Vulkan swapchain errors do not escape as uncaught validation errors.
        let scopes = dev.as_ref().map(|d| {
            (
                d.push_error_scope(ErrorFilter::Validation),
                d.push_error_scope(ErrorFilter::OutOfMemory),
                d.push_error_scope(ErrorFilter::Internal),
            )
        });

        let acquired = self.context.get_current_texture();

        if let Some((validation, oom, internal)) = scopes {
            // Pop strictly in reverse (LIFO) push order on a background microtask so the browser
            // scope stack is always balanced while keeping `get_current_texture` synchronous.
            let internal_fut = internal.pop();
            let oom_fut = oom.pop();
            let validation_fut = validation.pop();
            spawn_local(async move {
                let _ = internal_fut.await;
                let _ = oom_fut.await;
                let _ = validation_fut.await;
            });
        }

        match acquired {
            Ok(raw_tex) => {
                let texture = WebGpuTexture::from_raw(raw_tex, cfg.format, cfg.usage);
                CurrentSurfaceTexture::Success(WebGpuSurfaceTexture {
                    texture,
                    suboptimal: false,
                })
            }
            Err(err) => {
                let msg = js_error_message(&err);
                if msg.contains("InvalidStateError") || msg.contains("unconfigured") {
                    CurrentSurfaceTexture::Outdated
                } else {
                    CurrentSurfaceTexture::Lost
                }
            }
        }
    }
}