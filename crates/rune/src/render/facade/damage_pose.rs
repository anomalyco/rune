//! Damage, upload, surface, effect-warm, pose, and GPU usage forwarders on [`Renderer`].

use super::super::*;

/// Generates `#[inline]` methods on [`Renderer`] that forward their arguments unchanged to
/// `self.core` (`core`: `&self`, `core_mut`: `&mut self`).
macro_rules! forward_core {
    (@core $(#[$meta:meta])* $vis:vis fn $name:ident(&self $(, $arg:ident: $ty:ty)*) -> $ret:ty) => {
        $(#[$meta])*
        #[inline]
        $vis fn $name(&self $(, $arg: $ty)*) -> $ret { self.core.$name($($arg),*) }
    };
    (@core $(#[$meta:meta])* $vis:vis fn $name:ident(&self $(, $arg:ident: $ty:ty)*)) => {
        $(#[$meta])*
        #[inline]
        $vis fn $name(&self $(, $arg: $ty)*) { self.core.$name($($arg),*); }
    };
    (@core_mut $(#[$meta:meta])* $vis:vis fn $name:ident(&mut self $(, $arg:ident: $ty:ty)*) -> $ret:ty) => {
        $(#[$meta])*
        #[inline]
        $vis fn $name(&mut self $(, $arg: $ty)*) -> $ret { self.core.$name($($arg),*) }
    };
    (@core_mut $(#[$meta:meta])* $vis:vis fn $name:ident(&mut self $(, $arg:ident: $ty:ty)*)) => {
        $(#[$meta])*
        #[inline]
        $vis fn $name(&mut self $(, $arg: $ty)*) { self.core.$name($($arg),*); }
    };
    ($($(#[$meta:meta])* $kind:ident $vis:vis fn $name:ident($($args:tt)*) $(-> $ret:ty)?;)*) => {
        $(forward_core!(@$kind $(#[$meta])* $vis fn $name($($args)*) $(-> $ret)?);)*
    };
}

impl Renderer {
    forward_core! {
        core_mut pub fn release_damage_copy(&mut self);
        #[cfg(not(target_arch = "wasm32"))]
        #[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
        core_mut pub(crate) fn release_damage_retained(&mut self);
        #[allow(clippy::too_many_arguments)]
        core_mut pub(crate) fn arm_damage_culled(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, instances: &[Instance],
            rects: &[[u32; 4]], clear: [f32; 4], size: (u32, u32), format: rune_gpu::TextureFormat,
            copy_dst: bool
        );
        #[allow(clippy::too_many_arguments)]
        core_mut pub(crate) fn arm_damage_culled_with_synthetic(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, instances: &[Instance],
            rects: &[[u32; 4]], clear: [f32; 4], size: (u32, u32), format: rune_gpu::TextureFormat,
            copy_dst: bool, synthetic_present: bool
        );
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
        core pub(crate) fn supports_first_instance(&self) -> bool;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(clippy::too_many_arguments)]
        core_mut pub(crate) fn arm_damage_scroll_culled(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, instances: &[Instance],
            blit: ScrollBlit, rects: &[[u32; 4]], clear: [f32; 4], size: (u32, u32),
            format: rune_gpu::TextureFormat, copy_dst: bool
        ) -> bool;
        #[cfg_attr(not(test), allow(dead_code))]
        #[allow(clippy::too_many_arguments)]
        core_mut pub(crate) fn arm_cycle(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, paint: u64,
            instances: &[Instance], slots: &[u32], clear: [f32; 4], size: (u32, u32),
            format: rune_gpu::TextureFormat, copy_dst: bool
        ) -> Result<(), &'static str>;
        #[allow(clippy::too_many_arguments)]
        core_mut pub(crate) fn arm_loop(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, paint: u64,
            instances: &[Instance], patched: &[u32], clear: [f32; 4], size: (u32, u32),
            format: rune_gpu::TextureFormat, copy_dst: bool
        ) -> Result<Vec<[i32; 4]>, &'static str>;
        core pub(crate) fn damage_drawn(&self) -> rune_render::damaged::Drawn;
        #[cfg(not(target_arch = "wasm32"))]
        core pub(crate) fn set_damage_copy_target(&self, target: rune_render::CopyRingTarget);
        core pub(crate) fn disarm_damage(&self);
        #[cfg(any(test, not(target_arch = "wasm32")))]
        core pub(crate) fn arm_for_compositor(&self, on: bool);
        core pub(crate) fn effects_unchanged(&self);
        #[cfg_attr(
            not(any(test, all(unix, not(target_vendor = "apple"), not(target_os = "android")))),
            allow(dead_code)
        )]
        core pub(crate) fn redraws_in_place(&self, slots: bool) -> Result<(), &'static str>;
        #[cfg(not(target_arch = "wasm32"))]
        core pub(crate) fn can_present_whole_as_partial(
            &self, present: &[[i32; 4]], size: (u32, u32)
        ) -> bool;
        #[cfg_attr(not(test), allow(dead_code))]
        core pub(crate) fn draw_armed(
            &self, encoder: &mut rune_gpu::CommandEncoder, dst_view: &rune_gpu::TextureView
        ) -> bool;
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
        core pub(crate) fn note_armed_dirty_image(
            &self, instances: &[Instance], first_dirty_image: Option<usize>
        );
        #[cfg_attr(
            not(any(test, target_os = "macos", target_os = "android")),
            allow(dead_code)
        )]
        core pub(crate) fn before_submit(&self, encoder: &mut rune_gpu::CommandEncoder);
        core_mut pub(crate) fn write_buffer(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
            encoder: &mut rune_gpu::CommandEncoder, buffer: &rune_gpu::Buffer, offset: u64, data: &[u8]
        );
        core_mut pub fn upload_images(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, images: &mut ImageAtlas
        );
        #[cfg(target_os = "windows")]
        core_mut pub(crate) fn upload_images_retaining_cpu(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, images: &mut ImageAtlas
        );
        #[cfg(not(target_arch = "wasm32"))]
        core_mut pub(crate) fn clear_images(&mut self) -> bool;
        #[cfg(not(target_arch = "wasm32"))]
        #[cfg_attr(not(test), allow(dead_code))]
        core_mut pub(crate) fn prune_images(&mut self, images: &ImageAtlas) -> bool;
        core_mut pub fn prepare_lists(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, atlas: &mut Atlas,
            lists: &[&[Instance]], viewport: (u32, u32)
        ) -> Vec<std::ops::Range<u32>>;
        core_mut pub fn prepare(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, atlas: &mut Atlas,
            instances: &[Instance], viewport: (u32, u32)
        );
        core_mut pub(crate) fn prepare_ui(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, atlas: &mut Atlas,
            instances: &[Instance], viewport: (u32, u32)
        );
        #[cfg(target_os = "windows")]
        core_mut pub(crate) fn prepare_ui_retaining_cpu(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, atlas: &mut Atlas,
            instances: &[Instance], viewport: (u32, u32)
        );
        #[cfg_attr(not(any(all(test, not(target_arch = "wasm32")), target_os = "windows")), allow(dead_code))]
        core_mut pub(crate) fn set_retain_cpu_for_handover(&mut self, retain: bool);
        #[cfg_attr(not(any(all(test, not(target_arch = "wasm32")), target_os = "windows")), allow(dead_code))]
        core pub(crate) fn retain_cpu_for_handover(&self) -> bool;
        #[cfg(feature = "media")]
        core_mut pub(crate) fn build_surfaces(
            &mut self, device: &rune_gpu::Device, draws: &[crate::native_surface::SurfaceDraw],
            done: impl FnOnce() + Send + 'static
        );
        #[cfg_attr(not(test), allow(dead_code))]
        core pub(crate) fn element_shaders_pending(&self) -> bool;
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
        core pub(crate) fn async_pipelines_pending(&self) -> bool;
        #[cfg(target_os = "windows")]
        core_mut pub(crate) fn set_punched_surfaces(&mut self, keys: Vec<usize>);
        #[cfg(all(target_os = "windows", feature = "media"))]
        core_mut pub(crate) fn surface_punch_ready(&mut self) -> bool;
        #[cfg(all(target_os = "windows", feature = "media"))]
        core pub(crate) fn surface_drew_isolated(&self, key: usize) -> Option<bool>;
        #[cfg(feature = "media")]
        core_mut pub fn prepare_surfaces(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
            draws: &[crate::native_surface::SurfaceDraw], viewport: (u32, u32)
        );
        #[cfg(feature = "media")]
        core_mut pub fn surface_texture(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, surface: &crate::NativeSurface
        ) -> Result<Option<crate::native_surface::ImportedSurface>, String>;
        core pub(crate) fn last_instances(&self) -> Option<&[Instance]>;
        #[cfg(any(test, target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
        core_mut pub(crate) fn next_instances(
            &mut self, paint: u64, patched: Option<Vec<u32>>, instances: &[Instance]
        );
        core_mut pub(crate) fn next_instances_with_prefix(
            &mut self, paint: u64, patched: Option<Vec<u32>>, prefix: Option<UploadPrefixProof>,
            instances: &[Instance]
        );
        /// Cumulative telemetry for verified same-offset prefix skipping and shadow diffing.
        core pub fn upload_prefix_stats(&self) -> UploadPrefixStats;
        /// Atomically returns and zeroes [`Self::upload_prefix_stats`].
        core_mut pub fn take_upload_prefix_stats(&mut self) -> UploadPrefixStats;
        /// Resets [`Self::upload_prefix_stats`] to zero.
        core_mut pub fn reset_upload_prefix_stats(&mut self);
        /// Forces full bit-for-bit `[0..prefix_len)` shadow comparison whenever a prefix skip fires,
        /// even when `debug_assertions` are disabled.
        core_mut pub fn set_strict_upload_prefix_check(&mut self, strict: bool);
        core pub fn uber_shader(&self) -> &'static str;
        core pub fn attach_text(&self, atlas: &mut Atlas);
        #[cfg(any(target_arch = "wasm32", test))]
        #[cfg_attr(all(target_arch = "wasm32", not(feature = "webgl")), allow(dead_code))]
        core_mut pub(crate) fn mark_windfoil_unavailable(&mut self);
        core_mut pub(crate) fn set_frame_wake(&mut self, wake: &std::sync::Arc<crate::live::Wake>);
        #[doc(hidden)]
        core_mut pub fn compile_subpixel_now(
            &mut self, device: &rune_gpu::Device
        ) -> Result<(), String>;
        #[doc(hidden)]
        core_mut pub fn compile_pinned_now(
            &mut self, device: &rune_gpu::Device, kind: u32
        ) -> Result<(), String>;
        #[doc(hidden)]
        core_mut pub fn compile_pinned_classic_now(
            &mut self, device: &rune_gpu::Device, kind: u32
        ) -> Result<(), String>;
        #[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
        core_mut pub(crate) fn wait_pinned(&mut self);
        #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
        core pub(crate) fn note_first_frame_submitted(&self);
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
        core_mut pub(crate) fn warm_effects(&mut self, device: &rune_gpu::Device);
        core_mut pub fn set_prewarm_effects(&mut self, effects: impl Into<PrewarmEffects>);
        core pub fn prewarm_effects(&self) -> PrewarmEffects;
        #[doc(hidden)]
        #[cfg(not(target_arch = "wasm32"))]
        core_mut pub fn bench_trigger_effect_warm(&mut self, device: &rune_gpu::Device);
        #[doc(hidden)]
        #[cfg(not(target_arch = "wasm32"))]
        core_mut pub fn bench_wait_effect_warm(&mut self);
        #[doc(hidden)]
        #[cfg(not(target_arch = "wasm32"))]
        core_mut pub fn bench_wait_pinned(&mut self);
        #[doc(hidden)]
        #[cfg(not(target_arch = "wasm32"))]
        core pub fn bench_effect_warm_timing(
            &self
        ) -> std::sync::Arc<std::sync::Mutex<Option<(f64, f64)>>>;
        core_mut pub fn set_prewarm_shaders(
            &mut self, specs: impl IntoIterator<Item = crate::ShaderSpec>
        );
        core pub fn prewarm_shaders(&self) -> &[crate::ShaderSpec];
        core_mut pub fn prewarm_shader(&mut self, device: &rune_gpu::Device, spec: &crate::ShaderSpec);
        core pub fn shader_status(&self, device: &rune_gpu::Device, spec: &crate::ShaderSpec) -> crate::ShaderStatus;
        core_mut pub(crate) fn sync_element_shader_statuses(
            &mut self,
            device: &rune_gpu::Device,
            watched: &[u64],
            report: &mut dyn FnMut(u64, crate::ShaderStatus)
        );
        core_mut pub(crate) fn watch_element_shaders(
            &mut self,
            device: &rune_gpu::Device,
            watched: &[u64],
            report: &mut dyn FnMut(u64, crate::ShaderStatus)
        );
        core_mut pub(crate) fn warm_element_shaders(&mut self, device: &rune_gpu::Device);
        core_mut pub(crate) fn set_sync_element_shaders(&mut self, sync: bool);
        #[doc(hidden)]
        #[cfg(not(target_arch = "wasm32"))]
        core pub fn fill_drift(
            &self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, atlas: &Atlas
        ) -> FillDrift;
        #[doc(hidden)]
        #[cfg(not(target_arch = "wasm32"))]
        core pub fn fill_drift_with_text(
            &self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, text: &crate::text::TextSystem
        ) -> FillDrift;
        #[doc(hidden)]
        core pub fn make_backdrop_blur(&self, device: &rune_gpu::Device);
        #[doc(hidden)]
        core pub fn make_blur_atlas(&self, device: &rune_gpu::Device);
        #[doc(hidden)]
        core pub fn make_compact_glyph(&self, device: &rune_gpu::Device);
        #[cfg(target_os = "windows")]
        #[doc(hidden)]
        core pub fn make_rect_opaque(&self, device: &rune_gpu::Device);
        #[cfg(target_os = "windows")]
        #[doc(hidden)]
        core pub fn make_rect_fast(&self, device: &rune_gpu::Device);
        #[doc(hidden)]
        core pub fn make_compact_glyph_lcd(&self, device: &rune_gpu::Device);
        #[doc(hidden)]
        core pub fn make_glyph_lcd_atlas(&self, device: &rune_gpu::Device);
        #[doc(hidden)]
        core pub fn first_use_ms(&self, device: &rune_gpu::Device) -> Vec<(&'static str, f64)>;
        core pub(crate) fn pose_epochs(&self) -> (u64, u64);
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
        core pub(crate) fn armed_pose_image_binding_hash(&self) -> u64;
        core_mut pub(crate) fn disarm_pose(&mut self);
        core_mut pub(crate) fn clear_staged_pose(&mut self);
        core_mut pub(crate) fn stage_pose_op(
            &mut self, device: &rune_gpu::Device, op: pose::StagedPoseOp
        );
        core_mut pub(crate) fn take_staged_pose_op(&mut self) -> Option<pose::StagedPoseOp>;
        core pub(crate) fn is_armed_for(
            &self, layer_id: rune_present::RetainedLayerId,
            content_key: rune_present::LayerContentKey, base_stream_rev: u64, viewport: (u32, u32)
        ) -> bool;
        core pub(crate) fn can_execute_pose_plan(&self, plan: &rune_present::PosePlan) -> bool;
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
        core pub(crate) fn can_preflight_pose(
            &self, layer_id: rune_present::RetainedLayerId,
            content_key: rune_present::LayerContentKey, viewport: (u32, u32)
        ) -> bool;
        #[cfg_attr(not(test), allow(dead_code))]
        #[allow(clippy::too_many_arguments)]
        core_mut pub(crate) fn arm_pose_ui(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, atlas: &mut Atlas,
            prefix: &[Instance], retained: &[Instance], suffix: &[Instance], viewport: (u32, u32),
            plan: rune_present::PosePlan
        ) -> bool;
        #[cfg_attr(not(test), allow(dead_code))]
        core_mut pub(crate) fn draw_pose_only(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
            encoder: &mut rune_gpu::CommandEncoder, view: &rune_gpu::TextureView, clear: [f32; 4],
            plan: rune_present::PosePlan
        ) -> bool;
        core_mut pub(crate) fn draw_pose_only_with_stats(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
            encoder: &mut rune_gpu::CommandEncoder, view: &rune_gpu::TextureView, clear: [f32; 4],
            plan: rune_present::PosePlan
        ) -> Option<rune_present::PoseSubmit>;
        core_mut pub(crate) fn try_draw_staged_pose_only_with_stats(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
            encoder: &mut rune_gpu::CommandEncoder, view: &rune_gpu::TextureView, clear: [f32; 4],
            plan: rune_present::PosePlan
        ) -> Option<rune_present::PoseSubmit>;
        core_mut pub(crate) fn arm_and_draw_pose(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
            encoder: &mut rune_gpu::CommandEncoder, view: &rune_gpu::TextureView, clear: [f32; 4],
            input: pose::PoseArmInput<'_>
        ) -> Option<pose::ArmedPoseDraw>;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(dead_code)]
        core_mut pub(crate) fn poll_gpu_timer(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, device_lost: bool
        ) -> rune_render::CompletedTimestamps;
        #[cfg(not(target_arch = "wasm32"))]
        core_mut pub(crate) fn poll_gpu_timer_with_mode(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, device_lost: bool,
            mode: rune_render::gpu_timer::TimerPollMode
        ) -> rune_render::CompletedTimestamps;
        #[cfg(not(target_arch = "wasm32"))]
        core pub(crate) fn gpu_timer_has_idle_slot(&self) -> bool;
        #[cfg(not(target_arch = "wasm32"))]
        core pub(crate) fn has_gpu_timer(&self) -> bool;
        #[cfg(not(target_arch = "wasm32"))]
        core_mut pub(crate) fn begin_gpu_timer(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, frame_seq: u64,
            defer_end_to_post_pass: bool
        ) -> bool;
        #[cfg(not(target_arch = "wasm32"))]
        core pub(crate) fn active_gpu_post_pass_end_writes(
            &self
        ) -> Option<rune_gpu::RenderPassTimestampWrites<'_>>;
        #[cfg(not(target_arch = "wasm32"))]
        core_mut pub(crate) fn resolve_gpu_timer(&mut self, encoder: &mut rune_gpu::CommandEncoder);
        #[cfg(not(target_arch = "wasm32"))]
        core_mut pub(crate) fn finish_gpu_timer_submit(&mut self, queue: &rune_gpu::Queue);
        #[cfg(not(target_arch = "wasm32"))]
        core_mut pub(crate) fn abort_gpu_timer(&mut self);
        #[cfg(not(target_arch = "wasm32"))]
        core_mut pub(crate) fn release_gpu_timer(&mut self);
        #[cfg(not(target_arch = "wasm32"))]
        core pub(crate) fn reset_frame_draw_stats(&self);
        #[cfg(not(target_arch = "wasm32"))]
        core pub(crate) fn note_extra_draw_pass(&self, passes: u32, draws: u32);
        #[cfg(not(target_arch = "wasm32"))]
        core pub(crate) fn take_frame_draw_stats(&self) -> rune_render::FrameDrawStats;
        core pub fn layer_encode_passes(&self) -> u64;
        core pub fn is_pose_armed(&self) -> bool;
        core pub fn pose_16b_writes(&self) -> u64;
        core pub fn pose_chrome_quad_writes(&self) -> u64;
        core pub fn pose_chrome_bytes(&self) -> u64;
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
        core pub fn last_pose_submit(&self) -> Option<rune_present::PoseSubmit>;
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
        core_mut pub(crate) fn take_last_pose_submit(&mut self) -> Option<rune_present::PoseSubmit>;
        core pub fn pose_draws(&self) -> u64;
        core pub fn gpu_resource_usage(&self) -> GpuResourceUsage;
        core pub fn gpu_resource_usage_for(&self, window_id: u64) -> GpuResourceUsage;
        core pub(crate) fn max_texture_dim(&self) -> u32;
        core pub(crate) fn subtree_target_format(&self, srgb_blend: bool) -> rune_gpu::TextureFormat;
        core_mut pub(crate) fn render_subtree_to_readback(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, images: &mut ImageAtlas,
            atlas: &mut Atlas, capture: &SubtreeCapture, target_format: rune_gpu::TextureFormat
        ) -> rune_staging::Readback;
        #[cfg(not(target_arch = "wasm32"))]
        core_mut pub(crate) fn capture_prepared_subtree_pixels(
            &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, images: &mut ImageAtlas,
            atlas: &mut Atlas, capture: &SubtreeCapture
        ) -> Result<crate::Pixels, String>;
    }

    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn bench_calibrate_cpu_clock() {
        ensure_host_services();
        rune_render::RendererCore::bench_calibrate_cpu_clock();
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn new_warm(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> warmup::WarmRenderer {
        ensure_host_services();
        rune_render::RendererCore::new_warm(device, format)
    }

    #[cfg(test)]
    pub(crate) fn try_create(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        classic: bool,
    ) -> Result<Renderer, ShaderError> {
        ensure_host_services();
        Ok(Renderer {
            core: rune_render::RendererCore::try_create(device, format, classic)?,
            gpu_host: None,
        })
    }

    #[cfg(all(test, any(target_os = "windows", target_os = "macos")))]
    pub(crate) fn pipeline(
        device: &rune_gpu::Device,
        layout: &rune_gpu::PipelineLayout,
        shader: &rune_render::dxbc::Shaders,
        format: rune_gpu::TextureFormat,
        vertex_entry: &str,
        blend: Blend,
    ) -> rune_gpu::RenderPipeline {
        rune_render::RendererCore::pipeline(device, layout, shader, format, vertex_entry, blend)
    }

    #[cfg(test)]
    pub(crate) fn pipeline_with(
        device: &rune_gpu::Device,
        layout: &rune_gpu::PipelineLayout,
        shader: &rune_render::dxbc::Shaders,
        format: rune_gpu::TextureFormat,
        vertex_entry: &str,
        label: &str,
        blend: rune_gpu::BlendState,
    ) -> rune_gpu::RenderPipeline {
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

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn pipeline_with_blend(
        device: &rune_gpu::Device,
        layout: &rune_gpu::PipelineLayout,
        shader: &rune_render::dxbc::Shaders,
        format: rune_gpu::TextureFormat,
        vertex_entry: &str,
        label: &str,
        blend: Option<rune_gpu::BlendState>,
    ) -> rune_gpu::RenderPipeline {
        rune_render::RendererCore::pipeline_with_blend(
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
    pub(crate) fn image_texture(device: &rune_gpu::Device, width: u32, height: u32) -> rune_gpu::Texture {
        rune_render::RendererCore::image_texture(device, width, height)
    }

    #[cfg(test)]
    pub(crate) fn target_bytes(t: &rune_render::layers::Target) -> u64 {
        rune_render::RendererCore::target_bytes(t)
    }

    /// Scoped RAII guard forcing CPU atlas, image, and outline retention (and `Support::MasksOnly`)
    /// across every `prepare*`, `upload_images`, and `attach_text` call until dropped.
    #[cfg_attr(not(any(all(test, not(target_arch = "wasm32")), target_os = "windows")), allow(dead_code))]
    pub(crate) fn retain_cpu_for_handover_guard(&mut self) -> RetainCpuGuard<'_> {
        let prev = self.retain_cpu_for_handover();
        self.set_retain_cpu_for_handover(true);
        RetainCpuGuard { renderer: self, prev }
    }

    #[cfg(test)]
    pub(crate) fn write_rows(
        staging: &rune_staging::Staging,
        texture: &rune_gpu::Texture,
        data: &[u8],
        rows: (u32, u32),
    ) {
        rune_render::RendererCore::write_rows(staging, texture, data, rows);
    }
}

/// Restores `Renderer::retain_cpu_for_handover` on scope exit (including panic unwind).
#[cfg_attr(not(any(all(test, not(target_arch = "wasm32")), target_os = "windows")), allow(dead_code))]
pub(crate) struct RetainCpuGuard<'a> {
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
