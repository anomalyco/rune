//! Unconditional inherent [`Renderer`] forwarders dispatching caller-facing FX methods
//! through the `OnceLock`-backed [`super::fx_hooks::RendererFxHooks`] table, falling back to
//! `layers_core::fx_hooks::DEFAULT_RENDERER_FX_HOOKS` when unregistered or when `layer-effects`
//! is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]

use rune_core::HashMap;
use std::ops::Range;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};

use rune_paint::ResidentTileEntry;
use rune_paint::backdrop_math::{BackdropFilterDraw, EffectBackdropDraw};
use rune_paint::effects_pod::{
    LayerDropShadowDraw, LayerMaskDraw, LayerMotionBlurDraw, LayerScrollFadeBlurDraw,
};

use super::fx_hooks::renderer_hooks;
use super::{LayerStats, PrewarmEffects};
use crate::breaker;
use crate::element_shader::ElementShaderDraw;
use crate::residency::{GpuResourceUsage, LayerTally, OwnerResidency};
use crate::{ActivePass, Blend, EffectBackdropHook, EffectHook, GlyphAtlas, ImageAtlas, Instance, Renderer};

impl Renderer {
    #[doc(hidden)]
    #[inline(always)]
    pub fn set_backdrop_filters(&mut self, p0: &[BackdropFilterDraw]) { (renderer_hooks().set_backdrop_filters)(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn root_blur_occluded(&self, p0: u32, p1: bool) -> bool { (renderer_hooks().root_blur_occluded)(self, p0, p1) }
    #[inline(always)]
    pub fn has_backdrop_blur(&self) -> bool { (renderer_hooks().has_backdrop_blur)(self) }
    #[inline(always)]
    pub fn has_backdrop_blur_at(&self, p0: u32) -> bool { (renderer_hooks().has_backdrop_blur_at)(self, p0) }
    #[inline(always)]
    pub fn is_backdrop_blur_single_batch(&self) -> bool { (renderer_hooks().is_backdrop_blur_single_batch)(self) }
    #[inline(always)]
    pub fn backdrop_blur_pyramid_epoch(&self) -> Option<u64> { (renderer_hooks().backdrop_blur_pyramid_epoch)(self) }
    #[inline(always)]
    pub fn has_cached_backdrop_blur(&self, p0: u32, p1: rune_gpu::TextureFormat, p2: u64) -> bool { (renderer_hooks().has_cached_backdrop_blur)(self, p0, p1, p2) }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    pub fn backdrop_blur_encoded_passes(&self) -> u64 { (renderer_hooks().backdrop_blur_encoded_passes)(self) }
    #[inline(always)]
    pub fn prepare_backdrop_blur(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: bool, p5: bool, p6: bool) { (renderer_hooks().prepare_backdrop_blur)(self, p0, p1, p2, p3, p4, p5, p6) }
    #[inline(always)]
    pub fn draw_backdrop_blur(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: u32, p3: &Instance, p4: Option<usize>, p5: u32) { (renderer_hooks().draw_backdrop_blur)(self, p0, p1, p2, p3, p4, p5) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn root_pass_clear_bits(&self, p0: &rune_gpu::TextureView, p1: &rune_gpu::LoadOp<rune_gpu::Color>, p2: &Range<u32>, p3: bool) -> Option<[u64; 4]> { (renderer_hooks().root_pass_clear_bits)(self, p0, p1, p2, p3) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn whole_pass_cached_blur_epoch(&self, p0: &rune_gpu::TextureView, p1: rune_gpu::TextureFormat, p2: &rune_gpu::LoadOp<rune_gpu::Color>, p3: &Range<u32>, p4: bool) -> Option<u64> { (renderer_hooks().whole_pass_cached_blur_epoch)(self, p0, p1, p2, p3, p4) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn record_backdrop_blur_read(&self, p0: &mut rune_gpu::CommandEncoder) { (renderer_hooks().record_backdrop_blur_read)(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn set_effect_backdrops(&mut self, p0: &[EffectBackdropDraw]) { (renderer_hooks().set_effect_backdrops)(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn effect_backdrop_at(&self, p0: u32) -> Option<&EffectBackdropDraw> { (renderer_hooks().effect_backdrop_at)(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn effect_backdrop_batch_at(&self, p0: u32) -> Option<u32> { (renderer_hooks().effect_backdrop_batch_at)(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn prepare_effect_backdrops(&mut self, p0: &[Instance], p1: (u32, u32)) { (renderer_hooks().prepare_effect_backdrops)(self, p0, p1) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn warm_backdrop_blur_pipelines(&mut self, p0: &rune_gpu::Device, p1: bool) { (renderer_hooks().warm_backdrop_blur_pipelines)(self, p0, p1) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn set_prewarm_effects_if_hooked(&mut self, p0: PrewarmEffects) { (renderer_hooks().set_prewarm_effects_if_hooked)(self, p0) }
    #[inline(always)]
    pub fn warm_effects(&mut self, p0: &rune_gpu::Device) { (renderer_hooks().warm_effects)(self, p0) }
    #[inline(always)]
    pub fn poll_effect_warm(&mut self) { (renderer_hooks().poll_effect_warm)(self) }
    #[inline(always)]
    pub fn harvest_warmed_feature(&mut self, p0: &rune_gpu::Device, p1: breaker::Feature) -> Option<breaker::Verdict> { (renderer_hooks().harvest_warmed_feature)(self, p0, p1) }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline(always)]
    pub fn try_harvest_warmed_blur_atlas(&mut self, p0: &rune_gpu::Device) -> bool { (renderer_hooks().try_harvest_warmed_blur_atlas)(self, p0) }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline(always)]
    pub fn bench_trigger_effect_warm(&mut self, p0: &rune_gpu::Device) { (renderer_hooks().bench_trigger_effect_warm)(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn web_async_prewarm_effects(&self) -> PrewarmEffects { (renderer_hooks().web_async_prewarm_effects)(self) }
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[inline(always)]
    pub fn has_active_effect_warm_worker(&self) -> bool { (renderer_hooks().has_active_effect_warm_worker)(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline(always)]
    pub fn built_effects(&self) -> PrewarmEffects { (renderer_hooks().built_effects)(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline(always)]
    pub fn maybe_drop_startup_shader_modules(&mut self, p0: &rune_gpu::Device) { (renderer_hooks().maybe_drop_startup_shader_modules)(self, p0) }
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[inline(always)]
    pub fn wait_effect_warm(&mut self) { (renderer_hooks().wait_effect_warm)(self) }
    #[inline(always)]
    pub fn set_prewarm_effects(&mut self, p0: impl Into<PrewarmEffects>) { (renderer_hooks().set_prewarm_effects)(self, p0.into()) }
    #[inline(always)]
    pub fn prewarm_effects(&self) -> PrewarmEffects { (renderer_hooks().prewarm_effects)(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline(always)]
    pub fn bench_wait_effect_warm(&mut self) { (renderer_hooks().bench_wait_effect_warm)(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline(always)]
    pub fn bench_wait_pinned(&mut self) { (renderer_hooks().bench_wait_pinned)(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline(always)]
    pub fn bench_effect_warm_timing(&self) -> Arc<Mutex<Option<(f64, f64)>>> { (renderer_hooks().bench_effect_warm_timing)(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline(always)]
    pub fn bench_calibrate_cpu_clock() { (renderer_hooks().bench_calibrate_cpu_clock)() }
    #[inline(always)]
    pub fn isolates(&self, p0: usize) -> bool { (renderer_hooks().isolates)(self, p0) }
    #[inline(always)]
    pub fn add_layer_format(&mut self, p0: &rune_gpu::Device, p1: rune_gpu::TextureFormat) { (renderer_hooks().add_layer_format)(self, p0, p1) }
    #[inline(always)]
    pub fn blur_passes(&self) -> usize { (renderer_hooks().blur_passes)(self) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn layer_parent_key(&self, p0: Option<usize>) -> Option<(u64, u32)> { (renderer_hooks().layer_parent_key)(self, p0) }
    #[inline(always)]
    pub fn layer_blend(&self, p0: Option<usize>) -> Blend { (renderer_hooks().layer_blend)(self, p0) }
    #[cfg(feature = "media")]
    #[inline(always)]
    pub fn position_layer_surfaces(&self, p0: &rune_gpu::Queue) { (renderer_hooks().position_layer_surfaces)(self, p0) }
    #[inline(always)]
    pub fn rebind_layers(&mut self, p0: &rune_gpu::Device) { (renderer_hooks().rebind_layers)(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn rebind_active_composites(&mut self, p0: &rune_gpu::Device) { (renderer_hooks().rebind_active_composites)(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn rebind_spare_targets_for_shrink(&mut self, p0: &rune_gpu::Device) { (renderer_hooks().rebind_spare_targets_for_shrink)(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn trim_layer_slabs(&mut self) { (renderer_hooks().trim_layer_slabs)(self) }
    #[inline(always)]
    pub fn refresh_layer_bindings(&mut self, p0: &rune_gpu::Device) { (renderer_hooks().refresh_layer_bindings)(self, p0) }
    #[inline(always)]
    pub fn encode_layers(&self, p0: &mut rune_gpu::CommandEncoder) { (renderer_hooks().encode_layers)(self, p0) }
    #[inline(always)]
    pub fn encode_layers_with(&self, p0: &mut rune_gpu::CommandEncoder, p1: &mut EffectHook<'_>) { (renderer_hooks().encode_layers_with)(self, p0, p1) }
    #[inline(always)]
    pub fn encode_layers_with_backdrop(&self, p0: &mut rune_gpu::CommandEncoder, p1: &mut EffectBackdropHook<'_>) { (renderer_hooks().encode_layers_with_backdrop)(self, p0, p1) }
    #[inline(always)]
    pub fn effect_target(&self, p0: u32) -> Option<(Option<usize>, Option<[f32; 4]>)> { (renderer_hooks().effect_target)(self, p0) }
    #[inline(always)]
    pub fn layer_has_shader(&self, p0: Option<usize>) -> bool { (renderer_hooks().layer_has_shader)(self, p0) }
    #[inline(always)]
    pub fn target_frame(&self, p0: Option<usize>) -> ([f32; 2], [u32; 2]) { (renderer_hooks().target_frame)(self, p0) }
    #[inline(always)]
    pub fn encode_layers_timed(&self, p0: &mut rune_gpu::CommandEncoder, p1: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, p2: &mut EffectBackdropHook<'_>) { (renderer_hooks().encode_layers_timed)(self, p0, p1, p2) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn encode_layers_timed_inner(&self, p0: &mut rune_gpu::CommandEncoder, p1: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, p2: &mut EffectBackdropHook<'_>) -> bool { (renderer_hooks().encode_layers_timed_inner)(self, p0, p1, p2) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn encode_layers_timed_for_rects(&self, p0: &mut rune_gpu::CommandEncoder, p1: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, p2: &mut EffectBackdropHook<'_>, p3: Option<&[[u32; 4]]>) -> bool { (renderer_hooks().encode_layers_timed_for_rects)(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub fn layer_composite_pipeline(&self, p0: rune_gpu::TextureFormat) -> &rune_gpu::RenderPipeline { (renderer_hooks().layer_composite_pipeline)(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn capture_replay_layers(&self, p0: rune_gpu::TextureFormat) -> Option<Vec<crate::draw::replay::ReplayLayerEntry>> { (renderer_hooks().capture_replay_layers)(self, p0) }
    #[inline(always)]
    pub fn draw_layer_range(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: Range<u32>, p3: Option<usize>, p4: &mut EffectBackdropHook<'_>) { (renderer_hooks().draw_layer_range)(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub fn validate_layer_range(&self, p0: &Range<u32>) { (renderer_hooks().validate_layer_range)(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn draw_culled_layer_runs(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: &[Range<u32>], p3: &mut EffectBackdropHook<'_>, p4: &mut Vec<usize>) { (renderer_hooks().draw_culled_layer_runs)(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub fn drop_layer_pipelines(&mut self, p0: bool) { (renderer_hooks().drop_layer_pipelines)(self, p0) }
    #[inline(always)]
    pub fn drop_layer_blur(&mut self) { (renderer_hooks().drop_layer_blur)(self) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn prepare_frame_layers(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: &rune_staging::Staging, p5: &mut dyn GlyphAtlas, p6: bool, p7: bool, p8: Option<usize>, p9: bool, p10: u64) { (renderer_hooks().prepare_frame_layers)(self, p0, p1, p2, p3, p4, p5, p6, p7, p8, p9, p10) }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    pub fn prepare_layers(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32)) { (renderer_hooks().prepare_layers)(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub fn prepare_layers_inner(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: bool) { (renderer_hooks().prepare_layers_inner)(self, p0, p1, p2, p3, p4) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn prepare_layer_shader_impl(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging, p2: usize, p3: usize, p4: [f32; 4]) { (renderer_hooks().prepare_layer_shader_impl)(self, p0, p1, p2, p3, p4) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn check_layer_shaders_impl(&mut self, p0: &rune_gpu::Device) { (renderer_hooks().check_layer_shaders_impl)(self, p0) }
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
    #[inline(always)]
    pub fn precheck_layer_features(&mut self, p0: &rune_gpu::Device, p1: &[Instance]) { (renderer_hooks().precheck_layer_features)(self, p0, p1) }
    #[inline(always)]
    pub fn set_cache_budget(&mut self, p0: u64) { (renderer_hooks().set_cache_budget)(self, p0) }
    #[inline(always)]
    pub fn cache_budget(&self) -> u64 { (renderer_hooks().cache_budget)(self) }
    #[cfg(any(target_os = "linux", target_os = "windows", any(test, feature = "test-hooks")))]
    #[inline(always)]
    pub fn clear_layer_cache_tags(&mut self) { (renderer_hooks().clear_layer_cache_tags)(self) }
    #[inline(always)]
    pub fn invalidate_layer_format(&mut self, p0: rune_gpu::TextureFormat) { (renderer_hooks().invalidate_layer_format)(self, p0) }
    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    #[inline(always)]
    pub fn report_pools(&self) { (renderer_hooks().report_pools)(self) }
    #[inline(always)]
    pub fn backdrop_frame(&self, p0: (u32, u32), p1: bool) -> ([u32; 2], [u32; 2]) { (renderer_hooks().backdrop_frame)(self, p0, p1) }
    #[inline(always)]
    pub fn prepare_backdrops(&mut self, p0: &rune_gpu::Device, p1: (u32, u32), p2: bool) { (renderer_hooks().prepare_backdrops)(self, p0, p1, p2) }
    #[inline(always)]
    pub fn give_back(&mut self, p0: bool, p1: &mut HashMap<u64, u64>, p2: &ImageAtlas) -> bool { (renderer_hooks().give_back)(self, p0, p1, p2) }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    pub fn give_back_evicting_active(&mut self, p0: &mut HashMap<u64, u64>, p1: &ImageAtlas) -> bool { (renderer_hooks().give_back_evicting_active)(self, p0, p1) }
    #[cfg(target_os = "windows")]
    #[inline(always)]
    pub fn clear_dx12_shader_cache(p0: &rune_gpu::Device) -> usize { (renderer_hooks().clear_dx12_shader_cache)(p0) }
    #[inline(always)]
    pub fn drop_shader_modules(&mut self) { (renderer_hooks().drop_shader_modules)(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub fn release_pipeline_cache(&mut self) { (renderer_hooks().release_pipeline_cache)(self) }
    #[inline(always)]
    pub fn trim_unused(&mut self, p0: &mut HashMap<u64, u64>, p1: &ImageAtlas) { (renderer_hooks().trim_unused)(self, p0, p1) }
    #[inline(always)]
    pub fn trim_uploads(&self) { (renderer_hooks().trim_uploads)(self) }
    #[inline(always)]
    pub fn has_oversized_uploads_in_flight(&self) -> bool { (renderer_hooks().has_oversized_uploads_in_flight)(self) }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    pub fn spare_layers(&self) -> usize { (renderer_hooks().spare_layers)(self) }
    #[inline(always)]
    pub fn sync_resident_caches(&self, p0: &mut HashMap<u64, u64>) { (renderer_hooks().sync_resident_caches)(self, p0) }
    #[inline(always)]
    pub fn layer_stats(&self) -> LayerStats { (renderer_hooks().layer_stats)(self) }
    #[inline(always)]
    pub fn collect_layer_and_blur_residency(&self, p0: &mut OwnerResidency, p1: &mut OwnerResidency) { (renderer_hooks().collect_layer_and_blur_residency)(self, p0, p1) }
    #[inline(always)]
    pub fn collect_layer_surface_residency(&self, p0: &mut LayerTally<'_>, p1: &mut OwnerResidency) { (renderer_hooks().collect_layer_surface_residency)(self, p0, p1) }
    #[inline(always)]
    pub fn collect_layer_gpu_resources(&self, p0: &mut GpuResourceUsage) { (renderer_hooks().collect_layer_gpu_resources)(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn maybe_expire_aged_spares(&mut self, p0: &rune_gpu::Device) -> bool { (renderer_hooks().maybe_expire_aged_spares)(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn tick_retained_age_and_expire_spares(&mut self, p0: &rune_gpu::Device) { (renderer_hooks().tick_retained_age_and_expire_spares)(self, p0) }
    #[inline(always)]
    pub fn trim_spare_to_warm(&mut self) { (renderer_hooks().trim_spare_to_warm)(self) }
    #[inline(always)]
    pub fn sync_staging_cpu_gauge(&self) { (renderer_hooks().sync_staging_cpu_gauge)(self) }
    #[inline(always)]
    pub fn sync_layers_and_staging_gauges(&mut self) { (renderer_hooks().sync_layers_and_staging_gauges)(self) }
    #[inline(always)]
    pub fn sync_effect_slices(&mut self, p0: &[ElementShaderDraw], p1: &[LayerMaskDraw], p2: &[LayerMotionBlurDraw], p3: &[LayerScrollFadeBlurDraw], p4: &[LayerDropShadowDraw], p5: &[BackdropFilterDraw]) { (renderer_hooks().sync_effect_slices)(self, p0, p1, p2, p3, p4, p5) }
    #[inline(always)]
    pub fn can_keep_unchanged_layers(&self, p0: usize, p1: (u32, u32), p2: &rune_staging::Staging) -> bool { (renderer_hooks().can_keep_unchanged_layers)(self, p0, p1, p2) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn record_tiled_layer_reads(&self, p0: &mut rune_gpu::CommandEncoder) { (renderer_hooks().record_tiled_layer_reads)(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn has_pending_tile_renders(&self) -> bool { (renderer_hooks().has_pending_tile_renders)(self) }
    #[inline(always)]
    pub fn sync_resident_cache_tiles(&mut self, p0: &mut HashMap<u64, ResidentTileEntry>) { (renderer_hooks().sync_resident_cache_tiles)(self, p0) }
}
