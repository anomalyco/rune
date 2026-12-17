//! Thin `#[inline(always)]` inherent `Renderer` forwarders delegating to the FX extension traits
//! in `crate::layers::fx_ext` so all core `rune-render`, `rune-runtime`, and `rune` callers keep
//! unchanged inherent method signatures.

#![allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;

use crate::backdrop_blur::{self, BackdropFilterDraw, BackdropPrefixSig};
use crate::breaker;
use crate::effect_backdrop::EffectBackdropDraw;
use crate::effect_warm::{PrewarmEffects, WebEffectWarmContext};
use crate::element_shader;
use crate::layers::blur_atlas::{BlurAtlasPlan, BlurCompositeSource};
use crate::layers::descriptor::DescriptorCtx;
use crate::layers::encode::TargetEncodeSync;
use crate::layers::scan::PlanGuard;
use crate::layers::tiles::{ResidentTileEntry, TiledFramePlan};
#[cfg(not(target_arch = "wasm32"))]
use crate::layers;
use crate::layers::{LayerStats, Target, drop_shadow, fx_ext, mask, motion_blur, scroll_fade_blur};
use crate::residency::{LayerTally, OwnerResidency};
use crate::{
    ActivePass, Blend, BlendMode, EffectBackdropHook, EffectHook, GlyphAtlas, ImageAtlas, Instance,
    Renderer,
};

impl Renderer {
    #[doc(hidden)]
    #[inline(always)]
    pub fn set_backdrop_filters(&mut self, p0: &[BackdropFilterDraw]) { <Self as fx_ext::BackdropBlurDrawFxExt>::set_backdrop_filters(self, p0) }
    #[inline(always)]
    pub(crate) fn root_blur_occluded(&self, p0: u32, p1: bool) -> bool { <Self as fx_ext::BackdropBlurDrawFxExt>::root_blur_occluded(self, p0, p1) }
    #[inline(always)]
    pub fn has_backdrop_blur(&self) -> bool { <Self as fx_ext::BackdropBlurDrawFxExt>::has_backdrop_blur(self) }
    #[inline(always)]
    pub fn has_backdrop_blur_at(&self, p0: u32) -> bool { <Self as fx_ext::BackdropBlurDrawFxExt>::has_backdrop_blur_at(self, p0) }
    #[inline(always)]
    pub fn is_backdrop_blur_single_batch(&self) -> bool { <Self as fx_ext::BackdropBlurDrawFxExt>::is_backdrop_blur_single_batch(self) }
    #[inline(always)]
    pub fn backdrop_blur_pyramid_epoch(&self) -> Option<u64> { <Self as fx_ext::BackdropBlurDrawFxExt>::backdrop_blur_pyramid_epoch(self) }
    #[inline(always)]
    pub fn has_cached_backdrop_blur(&self, p0: u32, p1: rune_gpu::TextureFormat, p2: u64) -> bool { <Self as fx_ext::BackdropBlurDrawFxExt>::has_cached_backdrop_blur(self, p0, p1, p2) }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    pub fn backdrop_blur_encoded_passes(&self) -> u64 { <Self as fx_ext::BackdropBlurDrawFxExt>::backdrop_blur_encoded_passes(self) }
    #[inline(always)]
    pub fn prepare_backdrop_blur(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: bool, p5: bool, p6: bool) { <Self as fx_ext::BackdropBlurDrawFxExt>::prepare_backdrop_blur(self, p0, p1, p2, p3, p4, p5, p6) }
    #[inline(always)]
    pub(crate) fn prepare_backdrop_blur_impl(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: bool, p5: bool, p6: bool) { <Self as fx_ext::BackdropBlurDrawFxExt>::prepare_backdrop_blur_impl(self, p0, p1, p2, p3, p4, p5, p6) }
    #[inline(always)]
    pub fn draw_backdrop_blur(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: u32, p3: &Instance, p4: Option<usize>, p5: u32) { <Self as fx_ext::BackdropBlurDrawFxExt>::draw_backdrop_blur(self, p0, p1, p2, p3, p4, p5) }
    #[inline(always)]
    pub(crate) fn draw_backdrop_blur_impl(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: u32, p3: &Instance, p4: Option<usize>, p5: u32) { <Self as fx_ext::BackdropBlurDrawFxExt>::draw_backdrop_blur_impl(self, p0, p1, p2, p3, p4, p5) }
    #[inline(always)]
    pub(crate) fn compute_backdrop_prefix_sig(&self, p0: &[Instance], p1: (u32, u32), p2: bool) -> Option<BackdropPrefixSig> { <Self as fx_ext::BackdropBlurPrefixFxExt>::compute_backdrop_prefix_sig(self, p0, p1, p2) }
    #[inline(always)]
    pub(crate) fn root_pass_clear_bits(&self, p0: &rune_gpu::TextureView, p1: &rune_gpu::LoadOp<rune_gpu::Color>, p2: &std::ops::Range<u32>, p3: bool) -> Option<[u64; 4]> { <Self as fx_ext::BackdropBlurPrefixFxExt>::root_pass_clear_bits(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub(crate) fn whole_pass_cached_blur_epoch(&self, p0: &rune_gpu::TextureView, p1: rune_gpu::TextureFormat, p2: &rune_gpu::LoadOp<rune_gpu::Color>, p3: &std::ops::Range<u32>, p4: bool) -> Option<u64> { <Self as fx_ext::BackdropBlurPrefixFxExt>::whole_pass_cached_blur_epoch(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub(crate) fn record_backdrop_blur_read(&self, p0: &mut rune_gpu::CommandEncoder) { <Self as fx_ext::BackdropBlurPrefixFxExt>::record_backdrop_blur_read(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn set_effect_backdrops(&mut self, p0: &[EffectBackdropDraw]) { <Self as fx_ext::EffectBackdropFxExt>::set_effect_backdrops(self, p0) }
    #[inline(always)]
    pub(crate) fn effect_backdrop_at(&self, p0: u32) -> Option<&EffectBackdropDraw> { <Self as fx_ext::EffectBackdropFxExt>::effect_backdrop_at(self, p0) }
    #[inline(always)]
    pub(crate) fn effect_backdrop_batch_at(&self, p0: u32) -> Option<u32> { <Self as fx_ext::EffectBackdropFxExt>::effect_backdrop_batch_at(self, p0) }
    #[inline(always)]
    pub(crate) fn prepare_effect_backdrops(&mut self, p0: &[Instance], p1: (u32, u32)) { <Self as fx_ext::EffectBackdropFxExt>::prepare_effect_backdrops(self, p0, p1) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn warm_backdrop_blur_pipelines(&mut self, p0: &rune_gpu::Device, p1: bool) { <Self as fx_ext::EffectWarmFxExt>::warm_backdrop_blur_pipelines(self, p0, p1) }
    #[inline(always)]
    pub(crate) fn warm_backdrop_blur_pipelines_impl(&mut self, p0: &rune_gpu::Device, p1: bool) { <Self as fx_ext::EffectWarmFxExt>::warm_backdrop_blur_pipelines_impl(self, p0, p1) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn set_prewarm_effects_if_hooked(&mut self, p0: PrewarmEffects) { <Self as fx_ext::EffectWarmHooksFxExt>::set_prewarm_effects_if_hooked(self, p0) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub fn warm_effects(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::EffectWarmHooks2FxExt>::warm_effects(self, p0) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub fn poll_effect_warm(&mut self) { <Self as fx_ext::EffectWarmHooks2FxExt>::poll_effect_warm(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub fn harvest_warmed_feature(&mut self, p0: &rune_gpu::Device, p1: breaker::Feature) -> Option<breaker::Verdict> { <Self as fx_ext::EffectWarmHooks2FxExt>::harvest_warmed_feature(self, p0, p1) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn harvest_warmed_affine(&mut self) -> Option<layers::affine::AffinePipelines> { <Self as fx_ext::EffectWarmHooks2FxExt>::harvest_warmed_affine(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn harvest_warmed_mask(&mut self) -> Option<layers::mask::MaskPipelines> { <Self as fx_ext::EffectWarmHooks2FxExt>::harvest_warmed_mask(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn harvest_warmed_scroll_fade_blur(&mut self) -> Option<layers::scroll_fade_blur::ScrollFadeBlurPipelines> { <Self as fx_ext::EffectWarmHooks2FxExt>::harvest_warmed_scroll_fade_blur(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn try_harvest_warmed_blur_atlas(&mut self, p0: &rune_gpu::Device) -> bool { <Self as fx_ext::EffectWarmHooks2FxExt>::try_harvest_warmed_blur_atlas(self, p0) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub fn harvest_warmed_backdrop_blur(&mut self) -> Option<backdrop_blur::WarmedBackdropBlur> { <Self as fx_ext::EffectWarmHooks2FxExt>::harvest_warmed_backdrop_blur(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline(always)]
    pub fn bench_trigger_effect_warm(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::EffectWarmHooks2FxExt>::bench_trigger_effect_warm(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn web_effect_warm_context(&self) -> WebEffectWarmContext { <Self as fx_ext::EffectWarmWebFxExt>::web_effect_warm_context(self) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn web_async_prewarm_effects(&self) -> PrewarmEffects { <Self as fx_ext::EffectWarmWebFxExt>::web_async_prewarm_effects(self) }
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[inline(always)]
    pub fn has_active_effect_warm_worker(&self) -> bool { <Self as fx_ext::EffectWarmWorkerFxExt>::has_active_effect_warm_worker(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn warm_effects_spawn_impl(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::EffectWarmWorkerFxExt>::warm_effects_spawn_impl(self, p0) }
    #[cfg(target_arch = "wasm32")]
    #[inline(always)]
    pub fn warm_effects(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::EffectWarmWorkerFxExt>::warm_effects(self, p0) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn built_effects(&self) -> PrewarmEffects { <Self as fx_ext::EffectWarmWorkerFxExt>::built_effects(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn poll_effect_warm_impl(&mut self) { <Self as fx_ext::EffectWarmWorkerFxExt>::poll_effect_warm_impl(self) }
    #[cfg(target_arch = "wasm32")]
    #[inline(always)]
    pub fn poll_effect_warm(&mut self) { <Self as fx_ext::EffectWarmWorkerFxExt>::poll_effect_warm(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn maybe_drop_startup_shader_modules(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::EffectWarmWorkerFxExt>::maybe_drop_startup_shader_modules(self, p0) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn harvest_warmed_feature_impl(&mut self, p0: &rune_gpu::Device, p1: breaker::Feature) -> Option<breaker::Verdict> { <Self as fx_ext::EffectWarmWorkerFxExt>::harvest_warmed_feature_impl(self, p0, p1) }
    #[cfg(target_arch = "wasm32")]
    #[inline(always)]
    pub fn harvest_warmed_feature(&mut self, p0: &rune_gpu::Device, p1: crate::breaker::Feature) -> Option<crate::breaker::Verdict> { <Self as fx_ext::EffectWarmWorkerFxExt>::harvest_warmed_feature(self, p0, p1) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn harvest_warmed_affine_impl(&mut self) -> Option<layers::affine::AffinePipelines> { <Self as fx_ext::EffectWarmWorkerFxExt>::harvest_warmed_affine_impl(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn harvest_warmed_mask_impl(&mut self) -> Option<layers::mask::MaskPipelines> { <Self as fx_ext::EffectWarmWorkerFxExt>::harvest_warmed_mask_impl(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn harvest_warmed_scroll_fade_blur_impl(&mut self) -> Option<layers::scroll_fade_blur::ScrollFadeBlurPipelines> { <Self as fx_ext::EffectWarmWorkerFxExt>::harvest_warmed_scroll_fade_blur_impl(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn try_harvest_warmed_blur_atlas_impl(&mut self, p0: &rune_gpu::Device) -> bool { <Self as fx_ext::EffectWarmWorkerFxExt>::try_harvest_warmed_blur_atlas_impl(self, p0) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn harvest_warmed_backdrop_blur_impl(&mut self) -> Option<backdrop_blur::WarmedBackdropBlur> { <Self as fx_ext::EffectWarmWorkerFxExt>::harvest_warmed_backdrop_blur_impl(self) }
    #[cfg(target_arch = "wasm32")]
    #[inline(always)]
    pub fn harvest_warmed_backdrop_blur(&mut self) -> Option<backdrop_blur::WarmedBackdropBlur> { <Self as fx_ext::EffectWarmWorkerFxExt>::harvest_warmed_backdrop_blur(self) }
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[inline(always)]
    pub fn wait_effect_warm(&mut self) { <Self as fx_ext::EffectWarmWorkerFxExt>::wait_effect_warm(self) }
    #[inline(always)]
    pub fn set_prewarm_effects(&mut self, p0: impl Into<PrewarmEffects>) { <Self as fx_ext::EffectWarmWorkerFxExt>::set_prewarm_effects(self, p0) }
    #[inline(always)]
    pub fn prewarm_effects(&self) -> PrewarmEffects { <Self as fx_ext::EffectWarmWorkerFxExt>::prewarm_effects(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline(always)]
    pub fn bench_wait_effect_warm(&mut self) { <Self as fx_ext::EffectWarmWorkerFxExt>::bench_wait_effect_warm(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline(always)]
    pub fn bench_wait_pinned(&mut self) { <Self as fx_ext::EffectWarmWorkerFxExt>::bench_wait_pinned(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline(always)]
    pub fn bench_effect_warm_timing(&self) -> Arc<Mutex<Option<(f64, f64)>>> { <Self as fx_ext::EffectWarmWorkerFxExt>::bench_effect_warm_timing(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline(always)]
    pub fn bench_calibrate_cpu_clock() { <Self as fx_ext::EffectWarmWorkerFxExt>::bench_calibrate_cpu_clock() }
    #[inline(always)]
    pub fn target_bytes(p0: &Target) -> u64 { <Self as fx_ext::LayersFxExt>::target_bytes(p0) }
    #[inline(always)]
    pub fn isolates(&self, p0: usize) -> bool { <Self as fx_ext::LayersFxExt>::isolates(self, p0) }
    #[inline(always)]
    pub fn add_layer_format(&mut self, p0: &rune_gpu::Device, p1: rune_gpu::TextureFormat) { <Self as fx_ext::LayersFxExt>::add_layer_format(self, p0, p1) }
    #[inline(always)]
    pub(crate) fn add_layer_format_impl(&mut self, p0: &rune_gpu::Device, p1: rune_gpu::TextureFormat) { <Self as fx_ext::LayersFxExt>::add_layer_format_impl(self, p0, p1) }
    #[inline(always)]
    pub fn blur_passes(&self) -> usize { <Self as fx_ext::LayersFxExt>::blur_passes(self) }
    #[inline(always)]
    pub(crate) fn layer_parent_key(&self, p0: Option<usize>) -> Option<(u64, u32)> { <Self as fx_ext::LayersFxExt>::layer_parent_key(self, p0) }
    #[inline(always)]
    pub fn layer_blend(&self, p0: Option<usize>) -> Blend { <Self as fx_ext::LayersFxExt>::layer_blend(self, p0) }
    #[cfg(feature = "media")]
    #[inline(always)]
    pub fn position_layer_surfaces(&self, p0: &rune_gpu::Queue) { <Self as fx_ext::LayersFxExt>::position_layer_surfaces(self, p0) }
    #[inline(always)]
    pub fn ensure_affine_layer_pipelines(&mut self, p0: &rune_gpu::Device, p1: bool) { <Self as fx_ext::LayersAffineFxExt>::ensure_affine_layer_pipelines(self, p0, p1) }
    #[inline(always)]
    pub fn rebind_layers(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::LayersBindingsRebindFxExt>::rebind_layers(self, p0) }
    #[inline(always)]
    pub(crate) fn rebind_active_composites(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::LayersBindingsRebindFxExt>::rebind_active_composites(self, p0) }
    #[inline(always)]
    pub(crate) fn rebind_spare_targets_for_shrink(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::LayersBindingsRebindFxExt>::rebind_spare_targets_for_shrink(self, p0) }
    #[inline(always)]
    pub(crate) fn trim_layer_slabs(&mut self) { <Self as fx_ext::LayersBindingsRebindFxExt>::trim_layer_slabs(self) }
    #[inline(always)]
    pub(crate) fn trim_layer_slabs_impl(&mut self) { <Self as fx_ext::LayersBindingsRebindFxExt>::trim_layer_slabs_impl(self) }
    #[inline(always)]
    pub fn rebind_stale_slab_targets(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::LayersBindingsRebindFxExt>::rebind_stale_slab_targets(self, p0) }
    #[inline(always)]
    pub fn rebind_if_stale(&mut self, p0: &rune_gpu::Device, p1: &mut Target) { <Self as fx_ext::LayersBindingsRebindFxExt>::rebind_if_stale(self, p0, p1) }
    #[inline(always)]
    pub fn refresh_layer_bindings(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::LayersBindingsRebindFxExt>::refresh_layer_bindings(self, p0) }
    #[inline(always)]
    pub(crate) fn refresh_layer_bindings_impl(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::LayersBindingsRebindFxExt>::refresh_layer_bindings_impl(self, p0) }
    #[inline(always)]
    pub fn encode_blur_atlas_depth(&self, p0: &mut rune_gpu::CommandEncoder, p1: u16, p2: &mut bool, p3: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, p4: &mut Vec<(Arc<TargetEncodeSync>, u64)>) { <Self as fx_ext::LayersBlurAtlasEncodeFxExt>::encode_blur_atlas_depth(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub fn draw_blur_atlas_run(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: usize, p3: Range<u32>, p4: BlurCompositeSource, p5: Option<usize>) { <Self as fx_ext::LayersBlurAtlasEncodeFxExt>::draw_blur_atlas_run(self, p0, p1, p2, p3, p4, p5) }
    #[inline(always)]
    pub(crate) fn draw_child_target_into_atlas(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: usize, p3: Blend) { <Self as fx_ext::LayersBlurAtlasEncodeFxExt>::draw_child_target_into_atlas(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub fn prepare_blur_atlas(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging, p2: &[Instance], p3: BlurAtlasPlan, p4: bool) { <Self as fx_ext::LayersBlurAtlasGpuFxExt>::prepare_blur_atlas(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub fn plan_blur_atlas(&mut self, p0: bool) -> BlurAtlasPlan { <Self as fx_ext::LayersBlurAtlasPlanFxExt>::plan_blur_atlas(self, p0) }
    #[inline(always)]
    pub(crate) fn can_keep_blur_atlas_layer(&self, p0: usize) -> bool { <Self as fx_ext::LayersBlurAtlasPlanFxExt>::can_keep_blur_atlas_layer(self, p0) }
    #[inline(always)]
    pub fn rebind_blur_atlas_composites(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::LayersBlurAtlasRebindFxExt>::rebind_blur_atlas_composites(self, p0) }
    #[inline(always)]
    pub fn detect_inline_cutouts(&mut self, p0: &[Instance]) { <Self as fx_ext::LayersCutoutFxExt>::detect_inline_cutouts(self, p0) }
    #[inline(always)]
    pub fn ensure_inline_cutout_pipelines(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::LayersCutoutFxExt>::ensure_inline_cutout_pipelines(self, p0) }
    #[inline(always)]
    pub fn upload_inline_cutouts(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging) { <Self as fx_ext::LayersCutoutFxExt>::upload_inline_cutouts(self, p0, p1) }
    #[inline(always)]
    pub fn draw_inline_cutout(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: u32, p3: Option<usize>) { <Self as fx_ext::LayersCutoutFxExt>::draw_inline_cutout(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub fn draw_inline_cutout_strip(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: u32, p3: &Target) { <Self as fx_ext::LayersCutoutFxExt>::draw_inline_cutout_strip(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub(crate) fn draw_inline_cutout_into_atlas(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: u32, p3: &crate::layers::blur_atlas::TileCaptureSlot) { <Self as fx_ext::LayersCutoutFxExt>::draw_inline_cutout_into_atlas(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub fn write_layer_quad(&mut self, p0: usize, p1: [f32; 4], p2: bool, p3: DescriptorCtx) { <Self as fx_ext::LayersDescriptorFxExt>::write_layer_quad(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub fn draw_drop_shadow_layer(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: BlendMode, p3: &Target, p4: usize) { <Self as fx_ext::LayersDropShadowEncodeFxExt>::draw_drop_shadow_layer(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub(crate) fn draw_drop_shadow_pass(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: BlendMode, p3: &Target, p4: usize) { <Self as fx_ext::LayersDropShadowEncodeFxExt>::draw_drop_shadow_pass(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub fn ensure_drop_shadow_layer_pipelines(&mut self, p0: &rune_gpu::Device, p1: bool) { <Self as fx_ext::LayersDropShadowGpuFxExt>::ensure_drop_shadow_layer_pipelines(self, p0, p1) }
    #[inline(always)]
    pub fn prepare_drop_shadows(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging, p2: &[Instance]) { <Self as fx_ext::LayersDropShadowGpuFxExt>::prepare_drop_shadows(self, p0, p1, p2) }
    #[inline(always)]
    pub fn encode_layers(&self, p0: &mut rune_gpu::CommandEncoder) { <Self as fx_ext::LayersEncodeFxExt>::encode_layers(self, p0) }
    #[inline(always)]
    pub fn encode_layers_with(&self, p0: &mut rune_gpu::CommandEncoder, p1: &mut EffectHook<'_>) { <Self as fx_ext::LayersEncodeFxExt>::encode_layers_with(self, p0, p1) }
    #[inline(always)]
    pub fn encode_layers_with_backdrop(&self, p0: &mut rune_gpu::CommandEncoder, p1: &mut EffectBackdropHook<'_>) { <Self as fx_ext::LayersEncodeFxExt>::encode_layers_with_backdrop(self, p0, p1) }
    #[inline(always)]
    pub fn effect_target(&self, p0: u32) -> Option<(Option<usize>, Option<[f32; 4]>)> { <Self as fx_ext::LayersEncodeFxExt>::effect_target(self, p0) }
    #[inline(always)]
    pub fn layer_has_shader(&self, p0: Option<usize>) -> bool { <Self as fx_ext::LayersEncodeFxExt>::layer_has_shader(self, p0) }
    #[inline(always)]
    pub fn target_frame(&self, p0: Option<usize>) -> ([f32; 2], [u32; 2]) { <Self as fx_ext::LayersEncodeFxExt>::target_frame(self, p0) }
    #[inline(always)]
    pub fn encode_layers_timed(&self, p0: &mut rune_gpu::CommandEncoder, p1: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, p2: &mut EffectBackdropHook<'_>) { <Self as fx_ext::LayersEncodeFxExt>::encode_layers_timed(self, p0, p1, p2) }
    #[inline(always)]
    pub(crate) fn encode_layers_timed_inner(&self, p0: &mut rune_gpu::CommandEncoder, p1: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, p2: &mut EffectBackdropHook<'_>) -> bool { <Self as fx_ext::LayersEncodeFxExt>::encode_layers_timed_inner(self, p0, p1, p2) }
    #[inline(always)]
    pub(crate) fn encode_layers_timed_for_rects(&self, p0: &mut rune_gpu::CommandEncoder, p1: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, p2: &mut EffectBackdropHook<'_>, p3: Option<&[[u32; 4]]>) -> bool { <Self as fx_ext::LayersEncodeFxExt>::encode_layers_timed_for_rects(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub(crate) fn encode_layers_timed_for_rects_impl(&self, p0: &mut rune_gpu::CommandEncoder, p1: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, p2: &mut EffectBackdropHook<'_>, p3: Option<&[[u32; 4]]>) -> bool { <Self as fx_ext::LayersEncodeFxExt>::encode_layers_timed_for_rects_impl(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub fn layer_composite_pipeline(&self, p0: rune_gpu::TextureFormat) -> &rune_gpu::RenderPipeline { <Self as fx_ext::LayersEncodeFxExt>::layer_composite_pipeline(self, p0) }
    #[inline(always)]
    pub fn draw_layer_range(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: Range<u32>, p3: Option<usize>, p4: &mut EffectBackdropHook<'_>) { <Self as fx_ext::LayersEncodeFxExt>::draw_layer_range(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub(crate) fn draw_layer_range_impl(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: Range<u32>, p3: Option<usize>, p4: &mut EffectBackdropHook<'_>) { <Self as fx_ext::LayersEncodeFxExt>::draw_layer_range_impl(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub fn ensure_blend_mode_pipelines(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::LayersEncodeFxExt>::ensure_blend_mode_pipelines(self, p0) }
    #[inline(always)]
    pub fn ensure_blend_modes_for_format(&mut self, p0: &rune_gpu::Device, p1: rune_gpu::TextureFormat) { <Self as fx_ext::LayersEncodeFxExt>::ensure_blend_modes_for_format(self, p0, p1) }
    #[inline(always)]
    pub fn validate_layer_range(&self, p0: &Range<u32>) { <Self as fx_ext::LayersEncodeFxExt>::validate_layer_range(self, p0) }
    #[inline(always)]
    pub(crate) fn draw_culled_layer_runs(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: &[Range<u32>], p3: &mut EffectBackdropHook<'_>, p4: &mut Vec<usize>) { <Self as fx_ext::LayersEncodeFxExt>::draw_culled_layer_runs(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub(crate) fn draw_culled_layer_runs_impl(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: &[Range<u32>], p3: &mut EffectBackdropHook<'_>, p4: &mut Vec<usize>) { <Self as fx_ext::LayersEncodeFxExt>::draw_culled_layer_runs_impl(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub fn drop_layer_pipelines(&mut self, p0: bool) { <Self as fx_ext::LayersHooksFxExt>::drop_layer_pipelines(self, p0) }
    #[inline(always)]
    pub fn drop_layer_blur(&mut self) { <Self as fx_ext::LayersHooksFxExt>::drop_layer_blur(self) }
    #[inline(always)]
    pub fn ensure_mask_layer_pipelines(&mut self, p0: &rune_gpu::Device, p1: bool) { <Self as fx_ext::LayersMaskFxExt>::ensure_mask_layer_pipelines(self, p0, p1) }
    #[inline(always)]
    pub fn upload_layer_masks(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging) { <Self as fx_ext::LayersMaskFxExt>::upload_layer_masks(self, p0, p1) }
    #[inline(always)]
    pub fn draw_masked_layer(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: BlendMode, p3: &Target, p4: usize) { <Self as fx_ext::LayersMaskFxExt>::draw_masked_layer(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub(crate) fn draw_masked_pass(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: BlendMode, p3: &Target, p4: usize) { <Self as fx_ext::LayersMaskFxExt>::draw_masked_pass(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub fn ensure_motion_blur_layer_pipelines(&mut self, p0: &rune_gpu::Device, p1: bool) { <Self as fx_ext::LayersMotionBlurGpuFxExt>::ensure_motion_blur_layer_pipelines(self, p0, p1) }
    #[inline(always)]
    pub fn upload_layer_motion_blurs(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging) { <Self as fx_ext::LayersMotionBlurGpuFxExt>::upload_layer_motion_blurs(self, p0, p1) }
    #[inline(always)]
    pub fn draw_motion_blur_layer(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: BlendMode, p3: &Target, p4: usize) { <Self as fx_ext::LayersMotionBlurGpuFxExt>::draw_motion_blur_layer(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub(crate) fn draw_motion_blur_pass(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: BlendMode, p3: &Target, p4: usize) { <Self as fx_ext::LayersMotionBlurGpuFxExt>::draw_motion_blur_pass(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub(crate) fn prepare_frame_layers(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: &rune_staging::Staging, p5: &mut dyn GlyphAtlas, p6: bool, p7: bool, p8: Option<usize>, p9: bool, p10: u64) { <Self as fx_ext::LayersPrepareFxExt>::prepare_frame_layers(self, p0, p1, p2, p3, p4, p5, p6, p7, p8, p9, p10) }
    #[inline(always)]
    pub(crate) fn prepare_frame_layers_impl(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: &rune_staging::Staging, p5: &mut dyn GlyphAtlas, p6: bool, p7: bool, p8: Option<usize>, p9: bool, p10: u64) { <Self as fx_ext::LayersPrepareFxExt>::prepare_frame_layers_impl(self, p0, p1, p2, p3, p4, p5, p6, p7, p8, p9, p10) }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    pub fn prepare_layers(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32)) { <Self as fx_ext::LayersPrepareFxExt>::prepare_layers(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub fn prepare_layers_inner(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: bool) { <Self as fx_ext::LayersPrepareFxExt>::prepare_layers_inner(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub(crate) fn prepare_layers_inner_impl(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: bool) { <Self as fx_ext::LayersPrepareFxExt>::prepare_layers_inner_impl(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub(crate) fn prepare_layer_shader_impl(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging, p2: usize, p3: usize, p4: [f32; 4]) { <Self as fx_ext::LayersPrepareFxExt>::prepare_layer_shader_impl(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub(crate) fn check_layer_shaders_impl(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::LayersPrepareFxExt>::check_layer_shaders_impl(self, p0) }
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
    #[inline(always)]
    pub fn precheck_layer_features(&mut self, p0: &rune_gpu::Device, p1: &[Instance]) { <Self as fx_ext::LayersPrepareFxExt>::precheck_layer_features(self, p0, p1) }
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
    #[inline(always)]
    pub(crate) fn precheck_layer_features_impl(&mut self, p0: &rune_gpu::Device, p1: &[Instance]) { <Self as fx_ext::LayersPrepareFxExt>::precheck_layer_features_impl(self, p0, p1) }
    #[inline(always)]
    pub fn set_cache_budget(&mut self, p0: u64) { <Self as fx_ext::LayersRestFxExt>::set_cache_budget(self, p0) }
    #[inline(always)]
    pub fn cache_budget(&self) -> u64 { <Self as fx_ext::LayersRestFxExt>::cache_budget(self) }
    #[inline(always)]
    pub(crate) fn drop_layer_pipelines_impl(&mut self, p0: bool) { <Self as fx_ext::LayersRestFxExt>::drop_layer_pipelines_impl(self, p0) }
    #[cfg(any(target_os = "linux", target_os = "windows", any(test, feature = "test-hooks")))]
    #[inline(always)]
    pub fn clear_layer_cache_tags(&mut self) { <Self as fx_ext::LayersRestFxExt>::clear_layer_cache_tags(self) }
    #[inline(always)]
    pub(crate) fn drop_layer_blur_impl(&mut self) { <Self as fx_ext::LayersRestFxExt>::drop_layer_blur_impl(self) }
    #[inline(always)]
    pub fn invalidate_layer_format(&mut self, p0: rune_gpu::TextureFormat) { <Self as fx_ext::LayersRestFxExt>::invalidate_layer_format(self, p0) }
    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    #[inline(always)]
    pub fn report_pools(&self) { <Self as fx_ext::LayersRestFxExt>::report_pools(self) }
    #[inline(always)]
    pub fn backdrop_frame(&self, p0: (u32, u32), p1: bool) -> ([u32; 2], [u32; 2]) { <Self as fx_ext::LayersRestFxExt>::backdrop_frame(self, p0, p1) }
    #[inline(always)]
    pub fn prepare_backdrops(&mut self, p0: &rune_gpu::Device, p1: (u32, u32), p2: bool) { <Self as fx_ext::LayersRestFxExt>::prepare_backdrops(self, p0, p1, p2) }
    #[inline(always)]
    pub fn give_back(&mut self, p0: bool, p1: &mut std::collections::HashMap<u64, u64>, p2: &ImageAtlas) -> bool { <Self as fx_ext::LayersRestFxExt>::give_back(self, p0, p1, p2) }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    pub fn give_back_evicting_active(&mut self, p0: &mut std::collections::HashMap<u64, u64>, p1: &ImageAtlas) -> bool { <Self as fx_ext::LayersRestFxExt>::give_back_evicting_active(self, p0, p1) }
    #[cfg(target_os = "windows")]
    #[inline(always)]
    pub fn clear_dx12_shader_cache(p0: &rune_gpu::Device) -> usize { <Self as fx_ext::LayersRestFxExt>::clear_dx12_shader_cache(p0) }
    #[inline(always)]
    pub fn drop_shader_modules(&mut self) { <Self as fx_ext::LayersRestFxExt>::drop_shader_modules(self) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub fn release_pipeline_cache(&mut self) { <Self as fx_ext::LayersRestFxExt>::release_pipeline_cache(self) }
    #[inline(always)]
    pub fn trim_unused(&mut self, p0: &mut std::collections::HashMap<u64, u64>, p1: &ImageAtlas) { <Self as fx_ext::LayersRestFxExt>::trim_unused(self, p0, p1) }
    #[inline(always)]
    pub fn trim_uploads(&self) { <Self as fx_ext::LayersRestFxExt>::trim_uploads(self) }
    #[inline(always)]
    pub fn has_oversized_uploads_in_flight(&self) -> bool { <Self as fx_ext::LayersRestFxExt>::has_oversized_uploads_in_flight(self) }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    pub fn spare_layers(&self) -> usize { <Self as fx_ext::LayersRestFxExt>::spare_layers(self) }
    #[inline(always)]
    pub fn sync_resident_caches(&self, p0: &mut std::collections::HashMap<u64, u64>) { <Self as fx_ext::LayersRestFxExt>::sync_resident_caches(self, p0) }
    #[inline(always)]
    pub fn layer_stats(&self) -> LayerStats { <Self as fx_ext::LayersRestFxExt>::layer_stats(self) }
    #[inline(always)]
    pub fn collect_layer_and_blur_residency(&self, p0: &mut OwnerResidency, p1: &mut OwnerResidency) { <Self as fx_ext::LayersRestResidencyFxExt>::collect_layer_and_blur_residency(self, p0, p1) }
    #[inline(always)]
    pub fn collect_layer_surface_residency(&self, p0: &mut LayerTally<'_>, p1: &mut OwnerResidency) { <Self as fx_ext::LayersRestResidencyFxExt>::collect_layer_surface_residency(self, p0, p1) }
    #[inline(always)]
    pub fn collect_layer_gpu_resources(&self, p0: &mut crate::residency::GpuResourceUsage) { <Self as fx_ext::LayersRestResidencyFxExt>::collect_layer_gpu_resources(self, p0) }
    #[inline(always)]
    pub(crate) fn maybe_expire_aged_spares(&mut self, p0: &rune_gpu::Device) -> bool { <Self as fx_ext::LayersRestSpareFxExt>::maybe_expire_aged_spares(self, p0) }
    #[inline(always)]
    pub(crate) fn tick_retained_age_and_expire_spares(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::LayersRestSpareFxExt>::tick_retained_age_and_expire_spares(self, p0) }
    #[inline(always)]
    pub fn trim_spare_to_warm(&mut self) { <Self as fx_ext::LayersRestSpareFxExt>::trim_spare_to_warm(self) }
    #[inline(always)]
    pub(crate) fn trim_spare_to_warm_impl(&mut self) { <Self as fx_ext::LayersRestSpareFxExt>::trim_spare_to_warm_impl(self) }
    #[inline(always)]
    pub fn sync_staging_cpu_gauge(&self) { <Self as fx_ext::LayersRestSpareFxExt>::sync_staging_cpu_gauge(self) }
    #[inline(always)]
    pub fn sync_layers_and_staging_gauges(&mut self) { <Self as fx_ext::LayersRestSpareFxExt>::sync_layers_and_staging_gauges(self) }
    #[inline(always)]
    pub(crate) fn invalidate_layer_format_layers_impl(&mut self) { <Self as fx_ext::LayersRestSpare2FxExt>::invalidate_layer_format_layers_impl(self) }
    #[inline(always)]
    pub(crate) fn give_back_layers_pre_impl(&mut self, p0: bool, p1: bool, p2: &mut std::collections::HashMap<u64, u64>) { <Self as fx_ext::LayersRestSpare2FxExt>::give_back_layers_pre_impl(self, p0, p1, p2) }
    #[inline(always)]
    pub(crate) fn give_back_layers_post_impl(&mut self, p0: bool) { <Self as fx_ext::LayersRestSpare2FxExt>::give_back_layers_post_impl(self, p0) }
    #[inline(always)]
    pub(crate) fn trim_unused_layers_pre_impl(&mut self, p0: &mut std::collections::HashMap<u64, u64>) { <Self as fx_ext::LayersRestSpare2FxExt>::trim_unused_layers_pre_impl(self, p0) }
    #[inline(always)]
    pub(crate) fn trim_unused_layers_post_impl(&mut self, p0: u64, p1: bool) { <Self as fx_ext::LayersRestSpare2FxExt>::trim_unused_layers_post_impl(self, p0, p1) }
    #[inline(always)]
    pub fn sync_effect_slices(&mut self, p0: &[element_shader::ElementShaderDraw], p1: &[mask::LayerMaskDraw], p2: &[motion_blur::LayerMotionBlurDraw], p3: &[scroll_fade_blur::LayerScrollFadeBlurDraw], p4: &[drop_shadow::LayerDropShadowDraw], p5: &[backdrop_blur::BackdropFilterDraw]) { <Self as fx_ext::LayersScanFxExt>::sync_effect_slices(self, p0, p1, p2, p3, p4, p5) }
    #[inline(always)]
    pub fn layer_plan_guard(&self, p0: usize, p1: (u32, u32)) -> PlanGuard { <Self as fx_ext::LayersScanFxExt>::layer_plan_guard(self, p0, p1) }
    #[inline(always)]
    pub fn scan_layer_instance(&mut self, p0: usize, p1: &Instance, p2: (u32, u32), p3: bool) { <Self as fx_ext::LayersScanFxExt>::scan_layer_instance(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub(crate) fn scan_layer_instance_inner(&mut self, p0: usize, p1: &Instance, p2: (u32, u32), p3: bool) { <Self as fx_ext::LayersScanFxExt>::scan_layer_instance_inner(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub fn can_keep_unchanged_layers(&self, p0: usize, p1: (u32, u32), p2: &rune_staging::Staging) -> bool { <Self as fx_ext::LayersScanKeepFxExt>::can_keep_unchanged_layers(self, p0, p1, p2) }
    #[inline(always)]
    pub fn try_keep_inline_only_layers(&mut self, p0: &[Instance], p1: (u32, u32), p2: &rune_staging::Staging, p3: usize) -> bool { <Self as fx_ext::LayersScanKeepFxExt>::try_keep_inline_only_layers(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub fn update_layer_render_reuse(&mut self, p0: &[Instance], p1: &rune_staging::Staging) { <Self as fx_ext::LayersScanReuseFxExt>::update_layer_render_reuse(self, p0, p1) }
    #[inline(always)]
    pub fn sync_kept_layer_reuse(&mut self, p0: &rune_staging::Staging) { <Self as fx_ext::LayersScanReuseFxExt>::sync_kept_layer_reuse(self, p0) }
    #[inline(always)]
    pub fn encode_scroll_fade_blur_layer(&self, p0: &mut rune_gpu::CommandEncoder, p1: usize, p2: &mut bool, p3: Option<&rune_gpu::RenderPassTimestampWrites<'_>>) { <Self as fx_ext::LayersScrollFadeBlurEncodeFxExt>::encode_scroll_fade_blur_layer(self, p0, p1, p2, p3) }
    #[inline(always)]
    pub fn draw_scroll_fade_blur_layer(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: usize, p3: Option<usize>, p4: &mut EffectBackdropHook<'_>) { <Self as fx_ext::LayersScrollFadeBlurEncodeFxExt>::draw_scroll_fade_blur_layer(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub fn ensure_scroll_fade_blur_pipelines(&mut self, p0: &rune_gpu::Device, p1: bool) { <Self as fx_ext::LayersScrollFadeBlurGpuFxExt>::ensure_scroll_fade_blur_pipelines(self, p0, p1) }
    #[inline(always)]
    pub fn prepare_scroll_fade_blurs(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging, p2: &[Instance]) { <Self as fx_ext::LayersScrollFadeBlurGpuFxExt>::prepare_scroll_fade_blurs(self, p0, p1, p2) }
    #[inline(always)]
    pub fn rebind_scroll_fade_blur_composites(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::LayersScrollFadeBlurGpuFxExt>::rebind_scroll_fade_blur_composites(self, p0) }
    #[inline(always)]
    pub fn plan_tiled_layers(&self, p0: bool, p1: u32, p2: u64) -> TiledFramePlan { <Self as fx_ext::LayersTilesGpuFxExt>::plan_tiled_layers(self, p0, p1, p2) }
    #[inline(always)]
    pub fn commit_tiled_layers(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging, p2: &[Instance], p3: TiledFramePlan, p4: u64) { <Self as fx_ext::LayersTilesGpuFxExt>::commit_tiled_layers(self, p0, p1, p2, p3, p4) }
    #[inline(always)]
    pub fn rebind_tiled_composites(&mut self, p0: &rune_gpu::Device) { <Self as fx_ext::LayersTilesGpuFxExt>::rebind_tiled_composites(self, p0) }
    #[inline(always)]
    pub(crate) fn record_tiled_layer_reads(&self, p0: &mut rune_gpu::CommandEncoder) { <Self as fx_ext::LayersTilesGpuFxExt>::record_tiled_layer_reads(self, p0) }
    #[doc(hidden)]
    #[inline(always)]
    pub fn has_pending_tile_renders(&self) -> bool { <Self as fx_ext::LayersTilesGpuFxExt>::has_pending_tile_renders(self) }
    #[inline(always)]
    pub fn sync_resident_cache_tiles(&mut self, p0: &mut HashMap<u64, ResidentTileEntry>) { <Self as fx_ext::LayersTilesGpuFxExt>::sync_resident_cache_tiles(self, p0) }
    #[inline(always)]
    pub fn draw_tile_range(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: Range<u32>, p3: usize, p4: &Target, p5: &[Range<u32>], p6: [f32; 2], p7: [u32; 2], p8: Option<[u32; 4]>) { <Self as fx_ext::LayersTilesGpuDrawFxExt>::draw_tile_range(self, p0, p1, p2, p3, p4, p5, p6, p7, p8) }
    #[inline(always)]
    pub fn plan_over_budget_tiled_layers(&self, p0: &mut TiledFramePlan, p1: bool, p2: u32, p3: u64) -> usize { <Self as fx_ext::LayersTilesOverBudgetFxExt>::plan_over_budget_tiled_layers(self, p0, p1, p2, p3) }
}
