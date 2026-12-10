//! Damage, upload, surface, effect-warm, pose, and residency forwarders on [`Renderer`].

use super::super::*;

impl Renderer {
    #[inline]
    pub fn release_damage_copy(&mut self) {
        self.core.release_damage_copy();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
    #[inline]
    pub(crate) fn release_damage_retained(&mut self) {
        self.core.release_damage_retained();
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn arm_damage_culled(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        instances: &[Instance],
        rects: &[[u32; 4]],
        clear: [f32; 4],
        size: (u32, u32),
        format: wgpu::TextureFormat,
        copy_dst: bool,
    ) {
        self.core.arm_damage_culled(
            device, queue, instances, rects, clear, size, format, copy_dst,
        );
    }

    #[cfg_attr(not(any(test, target_arch = "wasm32")), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn arm_cycle(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        paint: u64,
        instances: &[Instance],
        slots: &[u32],
        clear: [f32; 4],
        size: (u32, u32),
        format: wgpu::TextureFormat,
        copy_dst: bool,
    ) -> Result<(), &'static str> {
        self.core.arm_cycle(
            device, queue, paint, instances, slots, clear, size, format, copy_dst,
        )
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn arm_loop(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        paint: u64,
        instances: &[Instance],
        patched: &[u32],
        clear: [f32; 4],
        size: (u32, u32),
        format: wgpu::TextureFormat,
        copy_dst: bool,
    ) -> Result<Vec<[i32; 4]>, &'static str> {
        self.core.arm_loop(
            device, queue, paint, instances, patched, clear, size, format, copy_dst,
        )
    }

    #[inline]
    pub(crate) fn damage_drawn(&self) -> rune_render::damaged::Drawn {
        self.core.damage_drawn()
    }

    #[cfg(any(target_os = "windows", test))]
    #[inline]
    pub(crate) fn disarm_damage(&self) {
        self.core.disarm_damage();
    }

    #[cfg(any(test, not(target_arch = "wasm32")))]
    #[inline]
    pub(crate) fn arm_for_compositor(&self, on: bool) {
        self.core.arm_for_compositor(on);
    }

    #[inline]
    pub(crate) fn effects_unchanged(&self) {
        self.core.effects_unchanged();
    }

    #[cfg_attr(
        not(any(test, all(unix, not(target_vendor = "apple"), not(target_os = "android")))),
        allow(dead_code)
    )]
    #[inline]
    pub(crate) fn redraws_in_place(&self, slots: bool) -> Result<(), &'static str> {
        self.core.redraws_in_place(slots)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn can_present_whole_as_partial(
        &self,
        present: &[[i32; 4]],
        size: (u32, u32),
    ) -> bool {
        self.core.can_present_whole_as_partial(present, size)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn draw_armed(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        dst_view: &wgpu::TextureView,
    ) -> bool {
        self.core.draw_armed(encoder, dst_view)
    }

    #[inline]
    pub(crate) fn note_armed_dirty_image(
        &self,
        instances: &[Instance],
        first_dirty_image: Option<usize>,
    ) {
        self.core
            .note_armed_dirty_image(instances, first_dirty_image);
    }

    #[cfg_attr(
        not(any(test, target_os = "macos", target_os = "android")),
        allow(dead_code)
    )]
    #[inline]
    pub(crate) fn before_submit(&self, encoder: &mut wgpu::CommandEncoder) {
        self.core.before_submit(encoder);
    }

    #[inline]
    pub(crate) fn write_buffer(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        buffer: &wgpu::Buffer,
        offset: u64,
        data: &[u8],
    ) {
        self.core
            .write_buffer(device, queue, encoder, buffer, offset, data);
    }

    #[inline]
    pub fn upload_images(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        images: &mut ImageAtlas,
    ) {
        self.core.upload_images(device, queue, images);
    }

    #[cfg(target_os = "windows")]
    #[inline]
    pub(crate) fn upload_images_retaining_cpu(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        images: &mut ImageAtlas,
    ) {
        self.core.upload_images_retaining_cpu(device, queue, images);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn clear_images(&mut self) -> bool {
        self.core.clear_images()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn prune_images(&mut self, images: &ImageAtlas) -> bool {
        self.core.prune_images(images)
    }

    #[inline]
    pub fn prepare_lists(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        lists: &[&[Instance]],
        viewport: (u32, u32),
    ) -> Vec<std::ops::Range<u32>> {
        self.core
            .prepare_lists(device, queue, atlas, lists, viewport)
    }

    #[inline]
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        instances: &[Instance],
        viewport: (u32, u32),
    ) {
        self.core.prepare(device, queue, atlas, instances, viewport);
    }

    #[inline]
    pub(crate) fn prepare_ui(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        instances: &[Instance],
        viewport: (u32, u32),
    ) {
        self.core
            .prepare_ui(device, queue, atlas, instances, viewport);
    }

    #[cfg(target_os = "windows")]
    #[inline]
    pub(crate) fn prepare_ui_retaining_cpu(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        instances: &[Instance],
        viewport: (u32, u32),
    ) {
        self.core
            .prepare_ui_retaining_cpu(device, queue, atlas, instances, viewport);
    }

    #[inline]
    pub(crate) fn build_surfaces(
        &mut self,
        device: &wgpu::Device,
        draws: &[crate::native_surface::SurfaceDraw],
        done: impl FnOnce() + Send + 'static,
    ) {
        self.core.build_surfaces(device, draws, done);
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn surfaces_pending(&self) -> bool {
        self.core.surfaces_pending()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn element_shaders_pending(&self) -> bool {
        self.core.element_shaders_pending()
    }

    #[inline]
    pub(crate) fn async_pipelines_pending(&self) -> bool {
        self.core.async_pipelines_pending()
    }

    #[cfg(target_os = "windows")]
    #[inline]
    pub(crate) fn set_punched_surfaces(&mut self, keys: Vec<usize>) {
        self.core.set_punched_surfaces(keys);
    }

    #[cfg(target_os = "windows")]
    #[inline]
    pub(crate) fn surface_punch_ready(&mut self) -> bool {
        self.core.surface_punch_ready()
    }

    #[cfg(target_os = "windows")]
    #[inline]
    pub(crate) fn surface_drew_isolated(&self, key: usize) -> Option<bool> {
        self.core.surface_drew_isolated(key)
    }

    #[inline]
    pub fn prepare_surfaces(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        draws: &[crate::native_surface::SurfaceDraw],
        viewport: (u32, u32),
    ) {
        self.core.prepare_surfaces(device, queue, draws, viewport);
    }

    #[inline]
    pub fn surface_texture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        surface: &crate::NativeSurface,
    ) -> Result<Option<crate::native_surface::ImportedSurface>, String> {
        self.core.surface_texture(device, queue, surface)
    }

    #[inline]
    pub(crate) fn last_instances(&self) -> Option<&[Instance]> {
        self.core.last_instances()
    }

    #[inline]
    pub(crate) fn next_instances(
        &mut self,
        paint: u64,
        patched: Option<Vec<u32>>,
        instances: &[Instance],
    ) {
        self.core.next_instances(paint, patched, instances);
    }

    #[inline]
    pub(crate) fn next_instances_with_prefix(
        &mut self,
        paint: u64,
        patched: Option<Vec<u32>>,
        prefix: Option<UploadPrefixProof>,
        instances: &[Instance],
    ) {
        self.core
            .next_instances_with_prefix(paint, patched, prefix, instances);
    }

    /// Cumulative telemetry for verified same-offset prefix skipping and shadow diffing.
    #[inline]
    pub fn upload_prefix_stats(&self) -> UploadPrefixStats {
        self.core.upload_prefix_stats()
    }

    /// Atomically returns and zeroes [`Self::upload_prefix_stats`].
    #[inline]
    pub fn take_upload_prefix_stats(&mut self) -> UploadPrefixStats {
        self.core.take_upload_prefix_stats()
    }

    /// Resets [`Self::upload_prefix_stats`] to zero.
    #[inline]
    pub fn reset_upload_prefix_stats(&mut self) {
        self.core.reset_upload_prefix_stats();
    }

    /// Forces full bit-for-bit `[0..prefix_len)` shadow comparison whenever a prefix skip fires,
    /// even when `debug_assertions` are disabled.
    #[inline]
    pub fn set_strict_upload_prefix_check(&mut self, strict: bool) {
        self.core.set_strict_upload_prefix_check(strict);
    }

    #[inline]
    pub fn uber_shader(&self) -> &'static str {
        self.core.uber_shader()
    }

    #[inline]
    pub fn attach_text(&self, atlas: &mut Atlas) {
        self.core.attach_text(atlas);
    }

    #[cfg(any(target_arch = "wasm32", test))]
    #[inline]
    pub(crate) fn mark_windfoil_unavailable(&mut self) {
        self.core.mark_windfoil_unavailable();
    }

    #[inline]
    pub(crate) fn set_frame_wake(&mut self, wake: &std::sync::Arc<crate::live::Wake>) {
        self.core.set_frame_wake(wake);
    }

    #[doc(hidden)]
    #[inline]
    pub fn compile_subpixel_now(&mut self, device: &wgpu::Device) -> Result<(), String> {
        self.core.compile_subpixel_now(device)
    }

    #[doc(hidden)]
    #[inline]
    pub fn compile_pinned_now(&mut self, device: &wgpu::Device, kind: u32) -> Result<(), String> {
        self.core.compile_pinned_now(device, kind)
    }

    #[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
    #[inline]
    pub(crate) fn wait_pinned(&mut self) {
        self.core.wait_pinned();
    }

    #[inline]
    pub(crate) fn warm_effects(&mut self, device: &wgpu::Device) {
        self.core.warm_effects(device);
    }

    #[inline]
    pub fn set_prewarm_effects(&mut self, effects: impl Into<PrewarmEffects>) {
        self.core.set_prewarm_effects(effects);
    }

    #[inline]
    pub fn prewarm_effects(&self) -> PrewarmEffects {
        self.core.prewarm_effects()
    }

    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn bench_trigger_effect_warm(&mut self, device: &wgpu::Device) {
        self.core.bench_trigger_effect_warm(device);
    }

    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn bench_wait_effect_warm(&mut self) {
        self.core.bench_wait_effect_warm();
    }

    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn bench_wait_pinned(&mut self) {
        self.core.bench_wait_pinned();
    }

    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn bench_effect_warm_timing(&self) -> std::sync::Arc<std::sync::Mutex<Option<(f64, f64)>>> {
        self.core.bench_effect_warm_timing()
    }

    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn bench_calibrate_cpu_clock() {
        ensure_host_services();
        rune_render::RendererCore::bench_calibrate_cpu_clock();
    }

    #[inline]
    pub fn set_prewarm_shaders(&mut self, specs: impl IntoIterator<Item = crate::ShaderSpec>) {
        self.core.set_prewarm_shaders(specs);
    }

    #[inline]
    pub fn prewarm_shaders(&self) -> &[crate::ShaderSpec] {
        self.core.prewarm_shaders()
    }

    #[inline]
    pub fn prewarm_shader(&mut self, device: &wgpu::Device, spec: &crate::ShaderSpec) {
        self.core.prewarm_shader(device, spec);
    }

    #[inline]
    pub(crate) fn set_sync_element_shaders(&mut self, sync: bool) {
        self.core.set_sync_element_shaders(sync);
    }

    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn fill_drift(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &Atlas,
    ) -> FillDrift {
        self.core.fill_drift(device, queue, atlas)
    }

    #[doc(hidden)]
    #[inline]
    pub fn make_backdrop_blur(&self, device: &wgpu::Device) {
        self.core.make_backdrop_blur(device);
    }

    #[doc(hidden)]
    #[inline]
    pub fn first_use_ms(&self, device: &wgpu::Device) -> Vec<(&'static str, f64)> {
        self.core.first_use_ms(device)
    }

    #[inline]
    pub(crate) fn pose_epochs(&self) -> (u64, u64) {
        self.core.pose_epochs()
    }

    #[inline]
    pub(crate) fn disarm_pose(&mut self) {
        self.core.disarm_pose();
    }

    #[inline]
    pub(crate) fn clear_staged_pose(&mut self) {
        self.core.clear_staged_pose();
    }

    #[inline]
    pub(crate) fn stage_pose_op(&mut self, device: &wgpu::Device, op: pose::StagedPoseOp) {
        self.core.stage_pose_op(device, op);
    }

    #[inline]
    pub(crate) fn take_staged_pose_op(&mut self) -> Option<pose::StagedPoseOp> {
        self.core.take_staged_pose_op()
    }

    #[inline]
    pub(crate) fn is_armed_for(
        &self,
        layer_id: rune_present::RetainedLayerId,
        content_key: rune_present::LayerContentKey,
        base_stream_rev: u64,
        viewport: (u32, u32),
    ) -> bool {
        self.core
            .is_armed_for(layer_id, content_key, base_stream_rev, viewport)
    }

    #[inline]
    pub(crate) fn can_execute_pose_plan(&self, plan: &rune_present::PosePlan) -> bool {
        self.core.can_execute_pose_plan(plan)
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn can_preflight_pose(
        &self,
        layer_id: rune_present::RetainedLayerId,
        content_key: rune_present::LayerContentKey,
        viewport: (u32, u32),
    ) -> bool {
        self.core
            .can_preflight_pose(layer_id, content_key, viewport)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn arm_pose_ui(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        prefix: &[Instance],
        retained: &[Instance],
        suffix: &[Instance],
        viewport: (u32, u32),
        plan: rune_present::PosePlan,
    ) -> bool {
        self.core.arm_pose_ui(
            device, queue, atlas, prefix, retained, suffix, viewport, plan,
        )
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn draw_pose_only(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        clear: [f32; 4],
        plan: rune_present::PosePlan,
    ) -> bool {
        self.core
            .draw_pose_only(device, queue, encoder, view, clear, plan)
    }

    #[inline]
    pub(crate) fn draw_pose_only_with_stats(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        clear: [f32; 4],
        plan: rune_present::PosePlan,
    ) -> Option<rune_present::PoseSubmit> {
        self.core
            .draw_pose_only_with_stats(device, queue, encoder, view, clear, plan)
    }

    #[inline]
    pub(crate) fn try_draw_staged_pose_only_with_stats(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        clear: [f32; 4],
        plan: rune_present::PosePlan,
    ) -> Option<rune_present::PoseSubmit> {
        self.core
            .try_draw_staged_pose_only_with_stats(device, queue, encoder, view, clear, plan)
    }

    #[inline]
    pub(crate) fn arm_and_draw_pose(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        clear: [f32; 4],
        input: pose::PoseArmInput<'_>,
    ) -> Option<pose::ArmedPoseDraw> {
        self.core
            .arm_and_draw_pose(device, queue, encoder, view, clear, input)
    }

    #[inline]
    pub fn layer_encode_passes(&self) -> u64 {
        self.core.layer_encode_passes()
    }

    #[inline]
    pub fn is_pose_armed(&self) -> bool {
        self.core.is_pose_armed()
    }

    #[inline]
    pub fn pose_16b_writes(&self) -> u64 {
        self.core.pose_16b_writes()
    }

    #[inline]
    pub fn pose_chrome_quad_writes(&self) -> u64 {
        self.core.pose_chrome_quad_writes()
    }

    #[inline]
    pub fn pose_chrome_bytes(&self) -> u64 {
        self.core.pose_chrome_bytes()
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn last_pose_submit(&self) -> Option<rune_present::PoseSubmit> {
        self.core.last_pose_submit()
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_last_pose_submit(&mut self) -> Option<rune_present::PoseSubmit> {
        self.core.take_last_pose_submit()
    }

    #[inline]
    pub fn pose_draws(&self) -> u64 {
        self.core.pose_draws()
    }

    #[inline]
    pub fn residency(&self) -> WindowResidency {
        self.core.residency()
    }

    #[inline]
    pub fn residency_snapshot(
        &self,
        window_id: u64,
        atlas: Option<&Atlas>,
        images: Option<&ImageAtlas>,
    ) -> WindowResidency {
        self.core.residency_snapshot(window_id, atlas, images)
    }

    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    #[inline]
    pub(crate) fn format_residency_pools(&self) -> String {
        self.core.format_residency_pools()
    }

    #[inline]
    pub fn gpu_resource_usage(&self) -> GpuResourceUsage {
        self.core.gpu_resource_usage()
    }

    #[inline]
    pub fn gpu_resource_usage_for(&self, window_id: u64) -> GpuResourceUsage {
        self.core.gpu_resource_usage_for(window_id)
    }

    #[inline]
    pub(crate) fn max_texture_dim(&self) -> u32 {
        self.core.max_texture_dim()
    }

    #[inline]
    pub(crate) fn subtree_target_format(&self, srgb_blend: bool) -> wgpu::TextureFormat {
        self.core.subtree_target_format(srgb_blend)
    }

    #[inline]
    pub(crate) fn render_subtree_to_readback(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        images: &mut ImageAtlas,
        atlas: &mut Atlas,
        capture: &SubtreeCapture,
        target_format: wgpu::TextureFormat,
    ) -> rune_staging::Readback {
        self.core
            .render_subtree_to_readback(device, queue, images, atlas, capture, target_format)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn capture_prepared_subtree_pixels(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        images: &mut ImageAtlas,
        atlas: &mut Atlas,
        capture: &SubtreeCapture,
    ) -> Result<crate::Pixels, String> {
        self.core
            .capture_prepared_subtree_pixels(device, queue, images, atlas, capture)
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn new_warm(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
    ) -> warmup::WarmRenderer {
        ensure_host_services();
        rune_render::RendererCore::new_warm(device, format)
    }

    #[cfg(test)]
    pub(crate) fn try_create(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        classic: bool,
    ) -> Result<Renderer, ShaderError> {
        ensure_host_services();
        Ok(Renderer {
            core: rune_render::RendererCore::try_create(device, format, classic)?,
            gpu_host: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn pipeline(
        device: &wgpu::Device,
        layout: &wgpu::PipelineLayout,
        shader: &rune_render::dxbc::Shaders,
        format: wgpu::TextureFormat,
        vertex_entry: &str,
        blend: Blend,
    ) -> wgpu::RenderPipeline {
        rune_render::RendererCore::pipeline(device, layout, shader, format, vertex_entry, blend)
    }

    #[cfg(test)]
    pub(crate) fn pipeline_with(
        device: &wgpu::Device,
        layout: &wgpu::PipelineLayout,
        shader: &rune_render::dxbc::Shaders,
        format: wgpu::TextureFormat,
        vertex_entry: &str,
        label: &str,
        blend: wgpu::BlendState,
    ) -> wgpu::RenderPipeline {
        rune_render::RendererCore::pipeline_with(
            device,
            layout,
            shader,
            format,
            vertex_entry,
            label,
            blend,
        )
    }

    #[cfg(test)]
    pub(crate) fn image_texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
        rune_render::RendererCore::image_texture(device, width, height)
    }

    #[cfg(test)]
    pub(crate) fn target_bytes(t: &rune_render::layers::Target) -> u64 {
        rune_render::RendererCore::target_bytes(t)
    }

    #[cfg(test)]
    pub(crate) fn write_rows(
        staging: &rune_staging::Staging,
        texture: &wgpu::Texture,
        data: &[u8],
        rows: (u32, u32),
    ) {
        rune_render::RendererCore::write_rows(staging, texture, data, rows);
    }
}
