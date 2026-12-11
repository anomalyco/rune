//! Android `ANativeWindow` surface attachment and Vulkan-to-GLES fallback for [`LayerHost`].

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr::NonNull;

use crate::platform::embed_frame::EmbedSurfaceEvent;
use crate::render::Renderer;
use crate::runtime::RuntimeCore;
use crate::time::Instant;

use super::{AttachedSurface, LayerHostCore};

pub(crate) unsafe fn create_android_surface(
    instance: &wgpu::Instance,
    native_window: *mut c_void,
) -> Result<wgpu::Surface<'static>, String> {
    use winit::raw_window_handle::{
        AndroidDisplayHandle, AndroidNdkWindowHandle, RawDisplayHandle, RawWindowHandle,
    };
    let window = NonNull::new(native_window)
        .ok_or_else(|| "null ANativeWindow pointer".to_owned())?;
    let target = wgpu::SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: Some(RawDisplayHandle::Android(AndroidDisplayHandle::new())),
        raw_window_handle: RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(window)),
    };
    // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` that outlives
    // the returned surface until `LayerHost::detach_surface` or `LayerHost` drop.
    unsafe {
        instance
            .create_surface_unsafe(target)
            .map_err(|e| format!("create_surface_unsafe(AndroidNdk): {e}"))
    }
}

impl LayerHostCore {
    pub(super) unsafe fn from_native_window(
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<(Self, (f32, f32), f32, Instant), String> {
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` outliving this surface until detached.
        let acquired = unsafe {
            crate::platform::android::prewarm::gpu_and_surface_configured(
                native_window,
                false,
                |gpu, surface| {
                    Self::configure_embed_surface(
                        gpu,
                        surface,
                        viewport,
                        scale,
                        true,
                        false,
                        crate::WideColorBlend::Linear,
                        crate::WideColorDepth::Float16,
                        false,
                        "embedded native surface has no supported wgpu surface configuration",
                    )
                    .map_err(String::from)
                },
            )
        }?;
        let (config, vp, srgb_blend) = acquired.configured;
        Self::finish_from_configured(
            acquired.gpu,
            acquired.surface,
            config,
            vp,
            srgb_blend,
            false,
            crate::WideColorBlend::Linear,
            crate::WideColorDepth::Float16,
            false,
        )
        .map_err(String::from)
    }

    pub(super) unsafe fn attach_native_window(
        &mut self,
        rt: &mut RuntimeCore,
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<bool, String> {
        // Drop any previous swapchain before creating a new surface.
        self.detach_surface();
        let (srgb_blend, wide_color, wide_color_blend, wide_color_depth, transparent) = (
            rt.srgb_blend(),
            self.wide_color,
            self.wide_color_blend,
            rt.wide_color_depth(),
            self.transparent,
        );
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*` outliving this surface until detached.
        let acquired = unsafe {
            crate::platform::android::prewarm::reattach_gpu_and_surface_configured(
                &self.gpu,
                self.has_presented,
                native_window,
                false,
                |gpu, surface| {
                    Self::configure_embed_surface(
                        gpu,
                        surface,
                        viewport,
                        scale,
                        srgb_blend,
                        wide_color,
                        wide_color_blend,
                        wide_color_depth,
                        transparent,
                        "Android ANativeWindow has no supported wgpu surface configuration",
                    )
                    .map_err(String::from)
                },
            )
        }?;
        let (config, vp, effective_srgb_blend) = acquired.configured;
        let target_format = crate::window::blend_target(config.format, effective_srgb_blend);
        if acquired.replaced_gpu {
            let mut renderer = Renderer::try_new(&acquired.gpu.device, target_format)?;
            renderer.attach_gpu(&acquired.gpu);
            renderer.set_srgb_blend(effective_srgb_blend);
            if effective_srgb_blend != srgb_blend {
                rt.set_srgb_blend(effective_srgb_blend);
            }
            crate::window::rebuild_renderer_core(&acquired.gpu.device, &mut renderer, target_format, rt);
            rt.invalidate_text_atlas();
            rt.images.invalidate();
            self.gpu = acquired.gpu;
            self.renderer = renderer;
            self.has_presented = false;
        } else {
            if effective_srgb_blend != srgb_blend {
                rt.set_srgb_blend(effective_srgb_blend);
            }
            crate::window::rebuild_renderer_core(&self.gpu.device, &mut self.renderer, target_format, rt);
        }
        self.wide_color_depth = wide_color_depth;
        self.surface = Some(AttachedSurface { surface: acquired.surface, config });
        self.damage.reset();
        self.surface_health.step(EmbedSurfaceEvent::Resized);
        self.suspended = vp.suspended;
        rt.set_viewport(vp.logical, vp.scale);
        Ok(acquired.replaced_gpu)
    }
}