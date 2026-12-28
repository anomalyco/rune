//! Host GPU attachment, constructors, and associated helpers on Rune's [`Renderer`] facade.
//!
//! All `&self` / `&mut self` rendering, damage, upload, and residency methods delegate directly
//! through `Deref<Target = rune_render_core::RendererCore>` / `DerefMut` in `render.rs`.

#[cfg(feature = "native-surface")]
#[doc(hidden)] pub mod surface_backend;

use super::*;

/// [`Renderer::new`] and [`Renderer::new_classic`]'s shared failure, outlined so the panic
/// formatting stays off their inlined paths.
#[cold]
#[inline(never)]
fn renderer_init_panic(error: String) -> ! {
    panic!("{error}")
}

struct AttachedHostHooks {
    callbacks: super::gpu_loss::GpuCallbacks,
    #[cfg(not(target_arch = "wasm32"))]
    handle: crate::compose::GpuHandle,
}

impl rune_render_core::HostDeviceHooks for AttachedHostHooks {
    #[inline]
    fn is_lost(&self) -> bool {
        self.callbacks.is_lost()
    }

    #[inline]
    fn error_gen(&self) -> u64 {
        self.callbacks.error_gen()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn is_lost_or_terminal_failed(&self) -> bool {
        self.callbacks.is_lost() || self.callbacks.any_terminal_failed()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn with_live_device_for_trim(&self, f: &mut dyn FnMut(&rune_gpu::Device)) {
        self.handle.with(|device, _| f(device));
    }
}

impl Renderer {
    /// Attaches the owning [`Gpu`]'s instance, adapter, and callback state once at renderer setup
    /// so custom compositors can borrow them through [`crate::compose::Frame`].
    #[doc(hidden)] pub fn attach_gpu(&mut self, gpu: &Gpu) {
        let key = gpu.device_key();
        self.core.set_device_key(key);
        self.core
            .set_prefer_backdrop_blit(rune_render_core::should_prefer_backdrop_blit(Some(&gpu.adapter)));
        self.core.set_supports_first_instance(true);
        self.core.set_retained_damage_policy(
            rune_render_core::damaged::RetainedDamagePolicy::for_adapter(Some(&gpu.adapter)),
        );
        self.core.set_mobile_tbdr(
            rune_render_core::renderer_kind::is_mobile_tbdr_adapter(&gpu.adapter.get_info()),
        );
        self.core
            .set_host_hooks(Some(std::sync::Arc::new(AttachedHostHooks {
                callbacks: gpu.callbacks.clone(),
                #[cfg(not(target_arch = "wasm32"))]
                handle: gpu.handle(key),
            })));
        self.gpu_host = Some(Box::new(gpu.host()));
    }

    #[doc(hidden)] pub fn gpu_instance(&self) -> Option<&rune_gpu::Instance> {
        self.gpu_host.as_ref().map(|host| &host.instance)
    }

    #[doc(hidden)] pub fn gpu_adapter(&self) -> Option<&rune_gpu::Adapter> {
        self.gpu_host.as_ref().map(|host| &host.adapter)
    }

    #[doc(hidden)] pub fn outline_gliding(&self) -> Option<bool> {
        self.gpu_host.as_ref().map(|host| host.outline_gliding)
    }

    #[doc(hidden)] pub fn gpu_handle(&self) -> Option<crate::compose::GpuHandle> {
        let host = self.gpu_host.as_ref()?;
        Some(crate::compose::GpuHandle::new(
            host.lease.clone(),
            host.callbacks.lost_flag(),
            self.device_key(),
        ))
    }

    #[doc(hidden)] pub fn restore_device_callbacks(&self, device: &rune_gpu::Device) {
        if let Some(host) = &self.gpu_host {
            host.callbacks.restore(device);
        }
    }

    /// Nondestructive cumulative GPU upload prefix-skip and diff counter snapshot tagged with this
    /// renderer's `(device_key, upload_stats_epoch)` producer identity.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn fast_path_upload_snapshot(&self) -> crate::UploadFastPathSnapshot {
        let s = self.core.upload_prefix_stats();
        let r = s.reject_reasons;
        let mut snap = crate::UploadFastPathSnapshot::new();
        snap.write_calls = s.frames_total;
        snap.patched_calls = s.patched_frames;
        snap.prefix_hits = s.prefix_hits;
        snap.prefix_fallbacks = s.prefix_fallbacks;
        snap.skipped_prefix_instances = s.skipped_prefix_instances;
        snap.skipped_prefix_bytes = s.skipped_prefix_bytes;
        snap.scanned_instances = s.scanned_instances;
        snap.scanned_bytes = s.scanned_bytes;
        snap.compared_instances = s.compared_instances;
        snap.proof_compared_instances = s.proof_compared_instances;
        snap.uploaded_spans = s.uploaded_spans;
        snap.uploaded_instances = s.uploaded_instances;
        snap.uploaded_bytes = s.uploaded_bytes;
        snap.reject_reasons = crate::UploadRejectCounts {
            no_shadow_baseline: r.no_shadow_baseline,
            stream_or_paint_mismatch: r.stream_or_paint_mismatch,
            device_or_buffer_changed: r.device_or_buffer_changed,
            atlas_epoch_changed: r.atlas_epoch_changed,
            image_epoch_changed: r.image_epoch_changed,
            surface_or_env_changed: r.surface_or_env_changed,
            layer_or_effect_active: r.layer_or_effect_active,
            guard_mismatch: r.guard_mismatch,
        };
        snap.with_producer(
            self.core.device_key().as_u64(),
            self.core.upload_stats_epoch(),
        )
    }

    /// Nondestructive active spatial-node count and cumulative chunk-arena upload counter snapshot
    /// tagged with this renderer's device key producer identity.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)]
    pub fn fast_path_spatial_snapshot(
        &self,
        spatial_nodes_len: usize,
    ) -> crate::frame::stage::SpatialFastPathSnapshot {
        let s = self.core.chunk_arena_stats();
        let mut snap = crate::frame::stage::SpatialFastPathSnapshot::new()
            .with_producer(self.core.device_key().as_u64());
        snap.spatial_nodes_active =
            u32::try_from(spatial_nodes_len.saturating_sub(1)).unwrap_or(u32::MAX);
        snap.spatial_upload_bytes = s.spatial_bytes_uploaded;
        snap.chunk_hits = s.chunk_hits;
        snap.chunk_misses = s.chunk_misses;
        snap
    }

    pub fn new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Renderer {
        Self::try_new(device, format).unwrap_or_else(|error| renderer_init_panic(error))
    }

    pub fn try_new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Result<Renderer, String> {
        Self::try_new_classified(device, format).map_err(Into::into)
    }

    #[inline(never)]
    #[doc(hidden)] pub fn try_new_classified(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> Result<Renderer, ShaderError> {
        ensure_host_services();
        Ok(Renderer {
            core: Box::new(rune_render_core::RendererCore::try_new_classified(device, format)?),
            gpu_host: None,
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn try_new_warm(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> Result<warmup::WarmRenderer, ShaderError> {
        ensure_host_services();
        rune_render_core::RendererCore::try_new_warm(device, format)
    }

    #[doc(hidden)]
    pub fn new_classic(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Renderer {
        Self::try_new_classic(device, format).unwrap_or_else(|error| renderer_init_panic(error))
    }

    #[doc(hidden)]
    #[inline(never)]
    pub fn try_new_classic(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> Result<Renderer, String> {
        ensure_host_services();
        Ok(Renderer {
            core: Box::new(rune_render_core::RendererCore::try_new_classic(device, format)?),
            gpu_host: None,
        })
    }

    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
    #[inline]
    #[doc(hidden)] pub fn clear_dx12_shader_cache(device: &rune_gpu::Device) -> usize {
        rune_render_core::RendererCore::clear_dx12_shader_cache(device)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline]
    pub fn bench_calibrate_cpu_clock() {
        rune_render_core::RendererCore::bench_calibrate_cpu_clock();
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn new_warm(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> warmup::WarmRenderer {
        ensure_host_services();
        rune_render_core::RendererCore::new_warm(device, format)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(never)]
    #[doc(hidden)] pub fn try_create(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        classic: bool,
    ) -> Result<Renderer, ShaderError> {
        ensure_host_services();
        Ok(Renderer {
            core: Box::new(rune_render_core::RendererCore::try_create(device, format, classic)?),
            gpu_host: None,
        })
    }

    #[cfg(all(any(test, feature = "test-hooks"), any(target_os = "windows", all(target_os = "macos", feature = "wgpu-metal-fallback"))))]
    #[doc(hidden)] pub fn pipeline(
        device: &rune_gpu::Device,
        layout: &rune_gpu::PipelineLayout,
        shader: &rune_render_core::dxbc::Shaders,
        format: rune_gpu::TextureFormat,
        vertex_entry: &str,
        blend: Blend,
    ) -> rune_gpu::RenderPipeline {
        rune_render_core::RendererCore::pipeline(device, layout, shader, format, vertex_entry, blend)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn pipeline_with(
        device: &rune_gpu::Device,
        layout: &rune_gpu::PipelineLayout,
        shader: &rune_render_core::dxbc::Shaders,
        format: rune_gpu::TextureFormat,
        vertex_entry: &str,
        label: &str,
        blend: rune_gpu::BlendState,
    ) -> rune_gpu::RenderPipeline {
        rune_render_core::RendererCore::pipeline_with(
            device,
            layout,
            shader,
            format,
            vertex_entry,
            label,
            blend,
        )
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn pipeline_with_blend(
        device: &rune_gpu::Device,
        layout: &rune_gpu::PipelineLayout,
        shader: &rune_render_core::dxbc::Shaders,
        format: rune_gpu::TextureFormat,
        vertex_entry: &str,
        label: &str,
        blend: Option<rune_gpu::BlendState>,
    ) -> rune_gpu::RenderPipeline {
        rune_render_core::RendererCore::pipeline_with_blend(
            device,
            layout,
            shader,
            format,
            vertex_entry,
            label,
            blend,
        )
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn image_texture(device: &rune_gpu::Device, width: u32, height: u32) -> rune_gpu::Texture {
        rune_render_core::RendererCore::image_texture(device, width, height)
    }

    #[cfg(all(any(test, feature = "test-hooks"), any(feature = "layer-effects", feature = "test-hooks")))]
    #[doc(hidden)] pub fn target_bytes(t: &rune_render_fx::layers::Target) -> u64 {
        <rune_render_core::RendererCore as rune_render_fx::RendererFxAccessExt>::target_bytes(t)
    }

    /// Scoped RAII guard forcing CPU atlas, image, and outline retention (and `Support::MasksOnly`)
    /// across every `prepare*`, `upload_images`, and `attach_text` call until dropped.
    #[cfg_attr(not(any(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")), target_os = "windows")), allow(dead_code))]
    #[doc(hidden)] pub fn retain_cpu_for_handover_guard(&mut self) -> RetainCpuGuard<'_> {
        let prev = self.retain_cpu_for_handover();
        self.set_retain_cpu_for_handover(true);
        RetainCpuGuard { renderer: self, prev }
    }

    /// A window's or overlay's first native surface: lazily registers the `rune-media-surface` backend
    /// hooks and compiles its pipelines off the UI thread, calling `done` once ready.
    #[cfg(feature = "native-surface")]
    #[inline]
    pub fn build_surfaces(
        &mut self,
        device: &rune_gpu::Device,
        draws: &[crate::native_surface::SurfaceDraw],
        done: impl FnOnce() + Send + 'static,
    ) {
        if !draws.is_empty() {
            surface_backend::ensure_surface_backend_hooks();
        }
        self.core.build_surfaces_generic(device, draws, done);
    }

    /// Prepares native-surface draws for `viewport`, lazily registering the `rune-media-surface` backend
    /// hooks on the first non-empty draw list.
    #[cfg(feature = "native-surface")]
    #[inline]
    pub fn prepare_surfaces(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        draws: &[crate::native_surface::SurfaceDraw],
        viewport: (u32, u32),
    ) {
        if !draws.is_empty() {
            surface_backend::ensure_surface_backend_hooks();
        }
        self.core
            .prepare_surfaces_generic(device, queue, draws, viewport);
    }

    /// Imports `surface`'s current frame onto `device` as `wgpu::Texture` plane(s), reusing this
    /// renderer's per-device importer and texture cache across frames (and sharing it with
    /// `El::native_surface` draws when present).
    ///
    /// Returns `Ok(None)` when `surface` holds no frame, `Ok(Some(_))` with the imported plane
    /// texture(s) and colour/orientation metadata, or `Err` if importing failed (also stored on
    /// [`NativeSurface::last_error`](crate::NativeSurface::last_error)).
    ///
    /// Samples the surface's already-pushed frame mailbox; it does not drive a
    /// `Player`-backed surface unless that surface is also drawn in the view tree.
    #[cfg(feature = "native-surface")]
    pub fn surface_texture(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        surface: &crate::NativeSurface,
    ) -> Result<Option<crate::native_surface::ImportedSurface>, String> {
        surface_backend::ensure_surface_backend_hooks();
        surface_backend::downcast_imported_surface(
            self.core.import_surface_erased(device, queue, surface)?,
        )
    }

    /// Uploads a [`ScaledPaint`](crate::ScaledPaint)'s images, surfaces, element shaders, fade
    /// stops, glyph atlas changes, and instances at `scaled.size` for the renderer's current
    /// format, lazily registering the `rune-media-surface` backend hooks when `scaled.surfaces` is
    /// non-empty. Use [`Self::prepare_scaled_for_format`] when targeting a different format.
    #[cfg(feature = "native-surface")]
    #[inline]
    pub fn prepare_scaled<S: rune_render_core::scaled::ScaledSurface>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        images: &mut rune_image::pixels::ImageAtlas,
        atlas: &mut dyn rune_paint::atlas::GlyphAtlas,
        scaled: &rune_render_core::ScaledPaint<S>,
    ) {
        self.prepare_scaled_for_format(device, queue, images, atlas, scaled, self.core.format());
    }

    /// Uploads a [`ScaledPaint`](crate::ScaledPaint)'s images, surfaces, element shaders, fade
    /// stops, glyph atlas changes, and instances at `scaled.size` for destination `format`, lazily
    /// registering the `rune-media-surface` backend hooks when `scaled.surfaces` is non-empty.
    #[cfg(feature = "native-surface")]
    #[inline]
    pub fn prepare_scaled_for_format<S: rune_render_core::scaled::ScaledSurface>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        images: &mut rune_image::pixels::ImageAtlas,
        atlas: &mut dyn rune_paint::atlas::GlyphAtlas,
        scaled: &rune_render_core::ScaledPaint<S>,
        format: rune_gpu::TextureFormat,
    ) {
        if !scaled.surfaces.is_empty() {
            surface_backend::ensure_surface_backend_hooks();
        }
        self.core
            .prepare_scaled_for_format(device, queue, images, atlas, scaled, format);
    }

    /// Uploads `scaled`, encodes its isolated layers, and draws `range` into `view`, lazily
    /// registering the `rune-media-surface` backend hooks when `scaled.surfaces` is non-empty.
    #[cfg(feature = "native-surface")]
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn draw_scaled_target_range_with<S: rune_render_core::scaled::ScaledSurface>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        images: &mut rune_image::pixels::ImageAtlas,
        atlas: &mut dyn rune_paint::atlas::GlyphAtlas,
        scaled: &rune_render_core::ScaledPaint<S>,
        view: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        range: std::ops::Range<u32>,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        if !scaled.surfaces.is_empty() {
            surface_backend::ensure_surface_backend_hooks();
        }
        self.core.draw_scaled_target_range_with(
            device, queue, encoder, images, atlas, scaled, view, format, load, range, hook,
        );
    }

    /// Renders an isolated [`SubtreeCapture`](super::SubtreeCapture) (including its own native
    /// surfaces, if any) into a fresh readback buffer, lazily registering the `rune-media-surface`
    /// backend hooks when `capture.surfaces` is non-empty.
    #[inline]
    pub(crate) fn render_subtree_paint_to_readback(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        images: &mut rune_image::pixels::ImageAtlas,
        atlas: &mut dyn rune_paint::atlas::GlyphAtlas,
        capture: &super::SubtreeCapture,
        target_format: rune_gpu::TextureFormat,
    ) -> rune_staging::Readback {
        #[cfg(feature = "native-surface")]
        {
            if !capture.surfaces.is_empty() {
                surface_backend::ensure_surface_backend_hooks();
            }
            self.core.render_subtree_to_readback_with_surfaces(
                device, queue, images, atlas, &capture.paint, &capture.surfaces, target_format,
            )
        }
        #[cfg(not(feature = "native-surface"))]
        {
            self.core.render_subtree_to_readback(
                device, queue, images, atlas, &capture.paint, target_format,
            )
        }
    }

    /// Synchronously renders an isolated [`SubtreeCapture`](super::SubtreeCapture) (including its
    /// own native surfaces, if any) into straight-alpha sRGB [`Pixels`](crate::Pixels).
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn capture_subtree_paint_pixels(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        images: &mut rune_image::pixels::ImageAtlas,
        atlas: &mut dyn rune_paint::atlas::GlyphAtlas,
        capture: &super::SubtreeCapture,
    ) -> Result<crate::Pixels, String> {
        #[cfg(feature = "native-surface")]
        {
            if !capture.surfaces.is_empty() {
                surface_backend::ensure_surface_backend_hooks();
            }
            self.core.capture_prepared_subtree_pixels_with_surfaces(
                device, queue, images, atlas, &capture.paint, &capture.surfaces,
            )
        }
        #[cfg(not(feature = "native-surface"))]
        {
            self.core.capture_prepared_subtree_pixels(
                device, queue, images, atlas, &capture.paint,
            )
        }
    }

    /// Makes, times and drops every built-in pass Rune ships, in milliseconds each.
    #[cfg(feature = "native-surface")]
    #[doc(hidden)]
    pub fn first_use_ms(&self, device: &rune_gpu::Device) -> Vec<(&'static str, f64)> {
        surface_backend::ensure_surface_backend_hooks();
        self.core.first_use_ms(device)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn write_rows(
        staging: &rune_staging::Staging,
        texture: &rune_gpu::Texture,
        data: &[u8],
        rows: (u32, u32),
    ) {
        rune_render_core::RendererCore::write_rows(staging, texture, data, rows);
    }
}

/// Restores `Renderer::retain_cpu_for_handover` on scope exit (including panic unwind).
#[cfg_attr(not(any(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")), target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub struct RetainCpuGuard<'a> {
    renderer: &'a mut Renderer,
    prev: bool,
}

impl Drop for RetainCpuGuard<'_> {
    fn drop(&mut self) {
        self.renderer.set_retain_cpu_for_handover(self.prev);
    }
}

impl std::ops::Deref for RetainCpuGuard<'_> {
    type Target = Renderer;

    #[inline]
    fn deref(&self) -> &Renderer {
        self.renderer
    }
}

impl std::ops::DerefMut for RetainCpuGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Renderer {
        self.renderer
    }
}
