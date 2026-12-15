//! Public and crate-internal method delegation on Rune's [`Renderer`] facade.

mod damage_pose;
mod residency;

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

impl rune_render::HostDeviceHooks for AttachedHostHooks {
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
    pub(crate) fn attach_gpu(&mut self, gpu: &Gpu) {
        let key = gpu.device_key();
        self.core.set_device_key(key);
        self.core
            .set_prefer_backdrop_blit(rune_render::should_prefer_backdrop_blit(Some(&gpu.adapter)));
        self.core.set_supports_first_instance(
            gpu.adapter
                .get_downlevel_capabilities()
                .flags
                .contains(rune_gpu::DownlevelFlags::BASE_VERTEX),
        );
        self.core.set_retained_damage_policy(
            rune_render::damaged::RetainedDamagePolicy::for_adapter(Some(&gpu.adapter)),
        );
        self.core
            .set_host_hooks(Some(std::sync::Arc::new(AttachedHostHooks {
                callbacks: gpu.callbacks.clone(),
                #[cfg(not(target_arch = "wasm32"))]
                handle: gpu.handle(key),
            })));
        self.gpu_host = Some(gpu.host());
    }

    pub(crate) fn gpu_instance(&self) -> Option<&rune_gpu::Instance> {
        self.gpu_host.as_ref().map(|host| &host.instance)
    }

    pub(crate) fn gpu_adapter(&self) -> Option<&rune_gpu::Adapter> {
        self.gpu_host.as_ref().map(|host| &host.adapter)
    }

    pub(crate) fn outline_gliding(&self) -> Option<bool> {
        self.gpu_host.as_ref().map(|host| host.outline_gliding)
    }

    pub(crate) fn gpu_handle(&self) -> Option<crate::compose::GpuHandle> {
        let host = self.gpu_host.as_ref()?;
        Some(crate::compose::GpuHandle::new(
            host.lease.clone(),
            host.callbacks.lost_flag(),
            self.device_key(),
        ))
    }

    pub(crate) fn restore_device_callbacks(&self, device: &rune_gpu::Device) {
        if let Some(host) = &self.gpu_host {
            host.callbacks.restore(device);
        }
    }
}

impl Renderer {
    #[inline]
    pub fn device_key(&self) -> crate::compose::DeviceKey {
        self.core.device_key()
    }

    /// Monotonic producer epoch for [`Self::upload_prefix_stats`].
    #[inline]
    pub fn upload_stats_epoch(&self) -> u64 {
        self.core.upload_stats_epoch()
    }

    /// Nondestructive cumulative GPU upload prefix-skip and diff counter snapshot tagged with this
    /// renderer's `(device_key, upload_stats_epoch)` producer identity.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn fast_path_upload_snapshot(&self) -> crate::UploadFastPathSnapshot {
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

    pub fn new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Renderer {
        Self::try_new(device, format).unwrap_or_else(|error| renderer_init_panic(error))
    }

    pub fn try_new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Result<Renderer, String> {
        Self::try_new_classified(device, format).map_err(Into::into)
    }

    pub(crate) fn try_new_classified(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> Result<Renderer, ShaderError> {
        ensure_host_services();
        Ok(Renderer {
            core: rune_render::RendererCore::try_new_classified(device, format)?,
            gpu_host: None,
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn try_new_warm(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> Result<warmup::WarmRenderer, ShaderError> {
        ensure_host_services();
        rune_render::RendererCore::try_new_warm(device, format)
    }

    #[doc(hidden)]
    pub fn new_classic(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Renderer {
        Self::try_new_classic(device, format).unwrap_or_else(|error| renderer_init_panic(error))
    }

    #[doc(hidden)]
    pub fn try_new_classic(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> Result<Renderer, String> {
        ensure_host_services();
        Ok(Renderer {
            core: rune_render::RendererCore::try_new_classic(device, format)?,
            gpu_host: None,
        })
    }

    #[inline]
    pub fn set_srgb_blend(&mut self, enabled: bool) {
        self.core.set_srgb_blend(enabled);
    }

    #[inline]
    pub fn layer_format(&self) -> rune_gpu::TextureFormat {
        self.core.layer_format()
    }

    #[inline]
    pub fn set_fade_stops(&mut self, stops: [f32; 2]) {
        self.core.set_fade_stops(stops);
    }

    #[inline]
    pub fn fade_stops(&self) -> [f32; 2] {
        self.core.fade_stops()
    }

    #[inline]
    pub(crate) fn set_element_shaders(&mut self, shaders: &[ElementShaderDraw]) {
        self.core.set_element_shaders(shaders);
    }

    #[inline]
    pub(crate) fn set_layer_masks(&mut self, masks: &[LayerMaskDraw]) {
        self.core.set_layer_masks(masks);
    }

    #[inline]
    pub(crate) fn set_layer_motion_blurs(&mut self, blurs: &[LayerMotionBlurDraw]) {
        self.core.set_layer_motion_blurs(blurs);
    }

    #[inline]
    pub(crate) fn set_layer_scroll_fade_blurs(&mut self, blurs: &[LayerScrollFadeBlurDraw]) {
        self.core.set_layer_scroll_fade_blurs(blurs);
    }

    #[inline]
    pub(crate) fn set_layer_drop_shadows(&mut self, shadows: &[LayerDropShadowDraw]) {
        self.core.set_layer_drop_shadows(shadows);
    }

    #[inline]
    pub(crate) fn set_backdrop_filters(&mut self, filters: &[BackdropFilterDraw]) {
        self.core.set_backdrop_filters(filters);
    }

    #[inline]
    pub(crate) fn set_effect_backdrops(&mut self, draws: &[EffectBackdropDraw]) {
        self.core.set_effect_backdrops(draws);
    }

    #[inline]
    pub(crate) fn set_presence_blur_cohort(&mut self, cohort: &[crate::render::BlurCohortSlot]) {
        self.core.set_presence_blur_cohort(cohort);
    }

    #[inline]
    pub fn format(&self) -> rune_gpu::TextureFormat {
        self.core.format()
    }

    #[inline]
    pub fn srgb_blend(&self) -> bool {
        self.core.srgb_blend()
    }

    #[inline]
    pub fn add_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        self.core.add_format(device, format);
    }

    #[inline]
    pub fn set_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        self.core.set_format(device, format);
    }

    #[inline]
    pub(crate) fn try_set_format(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> Result<(), ShaderError> {
        self.core.try_set_format(device, format)
    }

    #[cfg(all(target_arch = "wasm32", feature = "webgl"))]
    #[inline]
    pub(crate) fn is_windfoil(&self) -> bool {
        self.core.is_windfoil()
    }

    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub(crate) fn set_uber_check_wake(&self, wake: crate::Waker) {
        self.core.set_uber_check_wake(wake);
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    pub(crate) fn poll_uber_check(&mut self) -> Option<String> {
        self.core.poll_uber_check()
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    pub(crate) fn checking_gpu(&self) -> bool {
        self.core.checking_gpu()
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    pub(crate) fn poll_breaker_checks(&mut self, device: &rune_gpu::Device) -> bool {
        self.core.poll_breaker_checks(device)
    }

    #[inline]
    pub fn draw_range(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        range: std::ops::Range<u32>,
    ) {
        self.core.draw_range(pass, format, range);
    }

    #[inline]
    pub fn draw_range_with(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        range: std::ops::Range<u32>,
        hook: &mut EffectHook<'_>,
    ) {
        self.core.draw_range_with(pass, format, range, hook);
    }

    #[inline]
    pub fn draw_with(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        clear: [f32; 4],
        hook: &mut EffectHook<'_>,
    ) {
        self.core.draw_with(encoder, view, clear, hook);
    }

    #[inline]
    pub fn draw_over_with(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        hook: &mut EffectHook<'_>,
    ) {
        self.core.draw_over_with(encoder, view, hook);
    }

    #[inline]
    pub fn draw_with_backdrop(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        clear: [f32; 4],
        hook: &mut EffectBackdropHook<'_>,
    ) {
        self.core.draw_with_backdrop(encoder, view, clear, hook);
    }

    #[inline]
    pub fn draw_over_with_backdrop(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        self.core.draw_over_with_backdrop(encoder, view, hook);
    }

    #[inline]
    pub fn draw_with_backdrop_load(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        self.core
            .draw_with_backdrop_load(encoder, view, load, hook);
    }

    #[inline]
    pub fn draw_target_range_with(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        range: std::ops::Range<u32>,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        self.core
            .draw_target_range_with(encoder, view, format, load, range, hook);
    }

    #[inline]
    pub fn prepare_scaled(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        images: &mut ImageAtlas,
        atlas: &mut Atlas,
        scaled: &crate::runtime::ScaledPaint,
    ) {
        self.core
            .prepare_scaled(device, queue, images, atlas, scaled);
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn draw_scaled_target_range_with(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        images: &mut ImageAtlas,
        atlas: &mut Atlas,
        scaled: &crate::runtime::ScaledPaint,
        view: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        range: std::ops::Range<u32>,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        self.core.draw_scaled_target_range_with(
            device, queue, encoder, images, atlas, scaled, view, format, load, range, hook,
        );
    }

    #[inline]
    pub fn set_glyph_pack_telemetry(&self, enabled: bool) {
        self.core.set_glyph_pack_telemetry(enabled);
    }

    #[inline]
    pub fn glyph_pack_telemetry_enabled(&self) -> bool {
        self.core.glyph_pack_telemetry_enabled()
    }

    #[inline]
    pub fn glyph_pack_stats(&self) -> GlyphPackStats {
        self.core.glyph_pack_stats()
    }

    #[inline]
    pub fn take_glyph_pack_stats(&self) -> GlyphPackStats {
        self.core.take_glyph_pack_stats()
    }

    #[inline]
    pub fn reset_glyph_pack_stats(&self) {
        self.core.reset_glyph_pack_stats();
    }

    #[inline]
    pub fn submit(
        &self,
        queue: &rune_gpu::Queue,
        encoder: rune_gpu::CommandEncoder,
    ) -> rune_gpu::SubmissionIndex {
        self.core.submit(queue, encoder)
    }

    #[cfg(any(target_os = "macos", target_os = "android"))]
    #[inline]
    pub(crate) fn submits_plainly(&self) -> bool {
        self.core.submits_plainly()
    }

    #[cfg(any(target_os = "macos", target_os = "android"))]
    #[inline]
    pub(crate) fn note_plain_submit(&self) -> rune_render::PlainSubmitPinGuard {
        self.core.note_plain_submit()
    }

    #[inline]
    pub fn draw(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        clear: [f32; 4],
    ) {
        self.core.draw(encoder, view, clear);
    }

    #[inline]
    pub fn draw_over(&self, encoder: &mut rune_gpu::CommandEncoder, view: &rune_gpu::TextureView) {
        self.core.draw_over(encoder, view);
    }

    #[inline]
    pub fn draw_timed(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        clear: [f32; 4],
        timestamps: Option<rune_gpu::RenderPassTimestampWrites<'_>>,
    ) {
        self.core.draw_timed(encoder, view, clear, timestamps);
    }

    #[inline]
    pub fn encode_layers(&self, encoder: &mut rune_gpu::CommandEncoder) {
        self.core.encode_layers(encoder);
    }

    #[inline]
    pub fn encode_layers_with(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        hook: &mut EffectHook<'_>,
    ) {
        self.core.encode_layers_with(encoder, hook);
    }

    #[inline]
    pub fn encode_layers_with_backdrop(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        self.core.encode_layers_with_backdrop(encoder, hook);
    }

    #[inline]
    pub fn effect_sites(&self) -> Vec<EffectSite<'_>> {
        self.core.effect_sites()
    }

    #[inline]
    pub fn set_cache_budget(&mut self, bytes: u64) {
        self.core.set_cache_budget(bytes);
    }

    #[inline]
    pub fn cache_budget(&self) -> u64 {
        self.core.cache_budget()
    }

    #[inline]
    pub fn layer_stats(&self) -> LayerStats {
        self.core.layer_stats()
    }

    #[cfg(any(target_arch = "wasm32", test))]
    #[inline]
    pub(crate) fn precheck_layer_features(
        &mut self,
        device: &rune_gpu::Device,
        instances: &[Instance],
    ) {
        self.core.precheck_layer_features(device, instances);
    }

    #[cfg(any(target_os = "linux", target_os = "windows", test))]
    #[inline]
    pub(crate) fn clear_layer_cache_tags(&mut self) {
        self.core.clear_layer_cache_tags();
    }

    #[inline]
    pub(crate) fn give_back(
        &mut self,
        all: bool,
        resident: &mut std::collections::HashMap<u64, u64>,
        images: &ImageAtlas,
    ) -> bool {
        self.core.give_back(all, resident, images)
    }

    #[cfg(target_os = "windows")]
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn clear_dx12_shader_cache(device: &rune_gpu::Device) -> usize {
        rune_render::RendererCore::clear_dx12_shader_cache(device)
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn drop_shader_modules(&mut self) {
        self.core.drop_shader_modules();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn release_pipeline_cache(&mut self) {
        self.core.release_pipeline_cache();
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn trim_unused(
        &mut self,
        resident: &mut std::collections::HashMap<u64, u64>,
        images: &ImageAtlas,
    ) {
        self.core.trim_unused(resident, images);
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn trim_spare_to_warm(&mut self) {
        self.core.trim_spare_to_warm();
    }

    #[inline]
    pub(crate) fn trim_uploads(&self) {
        self.core.trim_uploads();
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn has_oversized_uploads_in_flight(&self) -> bool {
        self.core.has_oversized_uploads_in_flight()
    }

    #[inline]
    pub(crate) fn damage_skip_prefix(
        &self,
        proof: Option<UploadPrefixProof>,
        instances: &[Instance],
    ) -> usize {
        self.core.damage_skip_prefix(proof, instances)
    }
}
