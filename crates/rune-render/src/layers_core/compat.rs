//! Thin compatibility re-exports and no-op `Renderer` fallbacks compiled only when `layer-effects`
//! is disabled (outside tests).
//!
//! All POD types, constants, descriptor tracking, `PageBindings`, `EncodeTracker`, `policy`,
//! `slab::bind_group`, and `LayersCore` are re-exported directly from `rune_paint` and
//! `crate::layers_core` with zero duplicated definitions.

#![forbid(unsafe_code)]
#![allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;
use std::ops::Range;

use crate::pipelines::cache::ShaderEffect;
use crate::residency::{LayerSurfaceClass as C, LayerTally, OwnerResidency};
use crate::{
    ActivePass, Blend, EffectBackdropHook, EffectHook, GlyphAtlas, ImageAtlas, Instance, Kind,
    Renderer, backdrop_blur, element_shader, pass, variant,
};

pub use super::CoreLayer as Layer;
pub use super::LayerStats;
pub use super::LayersCore as Layers;
pub use super::TargetBinds as Target;
pub use super::policy;
pub use super::policy::*;
pub use hooks::{register_layer_effects, register_layer_isolation, register_layer_shader_effects};
pub use rune_paint::ResidentTileEntry;
pub use rune_paint::is_scissor_clip;

pub mod rest {
    pub use super::super::{LAYERS_CPU_GAUGE, SPARE_TRIM_GRACE_FRAMES, STAGING_CPU_GAUGE};
}

pub mod encode {
    pub use super::super::encode_tracker::{EncodeTracker, EncoderKey, TargetEncodeSync};
}

pub mod descriptor {
    pub use super::super::descriptor::{
        BatchGuard, DescriptorCommit, DescriptorCtx, DescriptorSlot, PROJECTION_BYTES, QUAD_BYTES,
        SCROLL_FADE_BLUR_UNIFORM_BYTES, SlotMeta, SlotSync,
    };
    pub(crate) use super::super::descriptor::{
        TrackedDescriptorRegistry, TrackedDescriptorTable, confirm_tracked_encoder,
        drop_tracked_encoder, register_tracked_encoder,
    };
}

pub mod slab {
    pub(crate) use super::super::slab_bind::image_bind_group_mip;
    pub use super::super::slab_bind::{
        PROJ_BYTES, QUAD_STRIDE, align_projection_stride, bind_group,
    };
}

pub mod bindings {
    pub use super::super::page_bindings::PageBindings;
}

pub mod hooks {
    use super::Layers;
    use crate::Renderer;

    pub(crate) struct LayerEffectsHooks;
    pub(crate) struct LayerShaderEffectsHooks {
        pub(crate) clear_blur_atlas_all: fn(&mut Layers),
        pub(crate) build_blur_atlas_pipelines: fn(&mut Renderer, &rune_gpu::Device),
    }

    #[inline]
    pub fn register_layer_isolation() {}

    #[inline]
    pub fn register_layer_shader_effects() {}

    #[inline]
    pub fn register_layer_effects() {}

    #[inline(always)]
    pub(crate) fn get() -> Option<&'static LayerEffectsHooks> {
        None
    }

    #[inline(always)]
    pub(crate) fn shader_effects() -> Option<&'static LayerShaderEffectsHooks> {
        None
    }

    #[inline]
    pub(crate) fn ensure_cutout_format(
        _: &mut Renderer,
        _: &rune_gpu::Device,
        _: rune_gpu::TextureFormat,
    ) {
    }
}

pub mod affine {
    #[inline]
    pub fn source() -> String {
        String::new()
    }
}

pub mod blur_atlas {
    pub use rune_paint::BlurCohortSlot;

    #[inline]
    pub const fn blur_atlas_abi_hash() -> u64 {
        0x6ea9_5d6f_0a7b_39b1
    }
}

pub mod cutout {
    #[inline]
    pub fn source() -> String {
        String::new()
    }

    #[inline]
    pub const fn cutout_abi_hash() -> u64 {
        0x363c_c173_6613_0c63
    }
}

pub mod mask {
    pub use rune_paint::MAX_MASK_STOPS;
    pub use rune_paint::effects_pod::{LAYER_MASK_PARAM, LayerMaskDraw};

    #[inline]
    pub fn source() -> String {
        String::new()
    }

    #[inline]
    pub const fn layer_mask_abi_hash() -> u64 {
        0x8e17_1e95_6a57_61b3
    }
}

pub mod motion_blur {
    pub use rune_paint::MAX_MOTION_BLUR_RADIUS;
    pub use rune_paint::effects_pod::{
        LAYER_MOTION_BLUR_PARAM, LayerMotionBlurDraw, MAX_MOTION_BLUR_TAPS, MIN_MOTION_BLUR_PX,
    };

    #[inline]
    pub fn source() -> String {
        String::new()
    }

    #[inline]
    pub const fn motion_blur_abi_hash() -> u64 {
        0x74ca_6b5f_023f_bde2
    }
}

pub mod scroll_fade_blur {
    pub use rune_paint::effects_pod::{
        LAYER_SCROLL_FADE_BLUR_PARAM, LayerScrollFadeBlurDraw, MIN_SCROLL_FADE_BLUR_PX,
        ScrollFadeBlurEdge, ScrollFadeExemptRange,
    };

    #[inline]
    pub fn pass1_source() -> String {
        String::new()
    }

    #[inline]
    pub fn composite_source() -> String {
        String::new()
    }

    #[inline]
    pub const fn scroll_fade_blur_pass1_abi_hash() -> u64 {
        0x88ba_30ce_e974_5d44
    }

    #[inline]
    pub const fn scroll_fade_blur_composite_abi_hash() -> u64 {
        0xc083_7f96_aacd_6992
    }
}

pub mod drop_shadow {
    pub use rune_paint::effects_pod::{
        DropShadowEntry, LAYER_DROP_SHADOW_PARAM, LayerDropShadowDraw, MAX_DROP_SHADOWS,
    };

    pub const MAX_DROP_SHADOW_SIGMA: f32 = rune_paint::MAX_LAYER_BLUR_SIGMA;
    pub const ALPHA_BLUR_WGSL: &str = "";

    #[inline]
    pub fn composite_source() -> String {
        String::new()
    }

    #[inline]
    pub const fn drop_shadow_alpha_blur_abi_hash() -> u64 {
        0x64eb_7598_a154_520d
    }

    #[inline]
    pub const fn drop_shadow_composite_abi_hash() -> u64 {
        0x21dd_da2b_6bae_fe43
    }
}

pub mod tiles {
    pub use super::{ResidentTileEntry, can_tile_cache_bounds, tiled_cache_resident};
}

#[inline]
pub fn can_tile_cache_bounds(_: [f32; 4]) -> bool {
    false
}

#[inline]
pub fn tiled_cache_resident(
    _: &HashMap<u64, ResidentTileEntry>,
    _: u64,
    _: u64,
    _: [f32; 4],
    _: [f32; 4],
) -> bool {
    false
}

#[cfg(all(feature = "media", any(target_os = "windows", test, feature = "test-hooks")))]
#[inline]
pub fn isolated_surfaces<S>(
    draws: &[rune_image::place::SurfaceDraw<S>],
    _: &[Instance],
) -> Vec<bool> {
    vec![false; draws.len()]
}

fn element_shader_eq(
    a: &element_shader::ElementShaderDraw,
    b: &element_shader::ElementShaderDraw,
) -> bool {
    a.layer_instance == b.layer_instance
        && a.state_hash == b.state_hash
        && a.param_count == b.param_count
        && a.pending == b.pending
        && a.scale.to_bits() == b.scale.to_bits()
        && a.time.to_bits() == b.time.to_bits()
        && a.logical_size.map(f32::to_bits) == b.logical_size.map(f32::to_bits)
        && a.element_rect.map(f32::to_bits) == b.element_rect.map(f32::to_bits)
        && a.spec.content_hash() == b.spec.content_hash()
        && (std::ptr::eq(a.spec.entry_point(), b.spec.entry_point())
            || a.spec.entry_point() == b.spec.entry_point())
        && (std::ptr::eq(a.spec.source(), b.spec.source()) || a.spec.source() == b.spec.source())
        && a.params
            .iter()
            .zip(&b.params)
            .all(|(x, y)| x.map(f32::to_bits) == y.map(f32::to_bits))
}

impl Renderer {
    #[inline] pub fn target_bytes(_: &Target) -> u64 { 0 }
    #[inline] pub fn isolates(&self, _: usize) -> bool { false }
    #[inline] pub fn add_layer_format(&mut self, _: &rune_gpu::Device, _: rune_gpu::TextureFormat) {}
    #[inline] pub fn blur_passes(&self) -> usize { 0 }
    #[inline] pub(crate) fn layer_parent_key(&self, _: Option<usize>) -> Option<(u64, u32)> { None }
    #[inline] pub fn layer_blend(&self, _: Option<usize>) -> Blend { Blend::SourceOver }
    #[cfg(feature = "media")] #[inline] pub fn position_layer_surfaces(&self, _: &rune_gpu::Queue) {}
    #[inline] pub fn drop_layer_pipelines(&mut self, _: bool) {}
    #[inline] pub fn drop_layer_blur(&mut self) {}
    #[inline] pub fn rebind_layers(&mut self, _: &rune_gpu::Device) {}
    #[inline] pub(crate) fn rebind_active_composites(&mut self, _: &rune_gpu::Device) {}
    #[inline] pub(crate) fn rebind_spare_targets_for_shrink(&mut self, _: &rune_gpu::Device) {}
    #[inline] pub(crate) fn trim_layer_slabs(&mut self) {}
    #[inline] pub fn refresh_layer_bindings(&mut self, _: &rune_gpu::Device) {}
    #[inline] pub(crate) fn maybe_expire_aged_spares(&mut self, _: &rune_gpu::Device) -> bool { false }
    #[inline] pub(crate) fn tick_retained_age_and_expire_spares(&mut self, _: &rune_gpu::Device) {}
    #[inline] pub fn trim_spare_to_warm(&mut self) {}
    #[inline] pub(crate) fn record_tiled_layer_reads(&self, _: &mut rune_gpu::CommandEncoder) {}
    #[inline] pub fn has_pending_tile_renders(&self) -> bool { false }
    #[inline] pub fn sync_resident_cache_tiles(&mut self, out: &mut HashMap<u64, ResidentTileEntry>) { if !out.is_empty() { out.clear(); } }
    #[inline] pub fn sync_resident_caches(&self, out: &mut HashMap<u64, u64>) { if !out.is_empty() { out.clear(); } }
    #[inline] pub fn encode_layers(&self, encoder: &mut rune_gpu::CommandEncoder) { self.flush_uploads(encoder); }
    #[inline] pub fn encode_layers_with(&self, encoder: &mut rune_gpu::CommandEncoder, _: &mut EffectHook<'_>) { self.flush_uploads(encoder); }
    #[inline] pub fn encode_layers_with_backdrop(&self, encoder: &mut rune_gpu::CommandEncoder, _: &mut EffectBackdropHook<'_>) { self.flush_uploads(encoder); }
    #[inline] pub fn encode_layers_timed(&self, encoder: &mut rune_gpu::CommandEncoder, _: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, _: &mut EffectBackdropHook<'_>) { self.flush_uploads(encoder); }
    #[inline] pub(crate) fn encode_layers_timed_inner(&self, encoder: &mut rune_gpu::CommandEncoder, _: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, _: &mut EffectBackdropHook<'_>) -> bool { self.flush_uploads(encoder); false }
    #[inline] pub(crate) fn encode_layers_timed_for_rects(&self, encoder: &mut rune_gpu::CommandEncoder, _: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, _: &mut EffectBackdropHook<'_>, _: Option<&[[u32; 4]]>) -> bool { self.flush_uploads(encoder); false }
    #[inline] pub fn effect_target(&self, _: u32) -> Option<(Option<usize>, Option<[f32; 4]>)> { Some((None, None)) }
    #[inline] pub fn layer_has_shader(&self, _: Option<usize>) -> bool { false }
    #[inline] pub fn target_frame(&self, _: Option<usize>) -> ([f32; 2], [u32; 2]) { ([0.0, 0.0], [self.layers.viewport.0, self.layers.viewport.1]) }
    #[inline] pub fn layer_stats(&self) -> LayerStats { LayerStats::default() }
    #[inline] pub fn collect_layer_and_blur_residency(&self, _: &mut OwnerResidency, _: &mut OwnerResidency) {}
    #[inline] pub fn collect_layer_gpu_resources(&self, _: &mut crate::residency::GpuResourceUsage) {}
    #[cfg(any(target_os = "linux", target_os = "windows", any(test, feature = "test-hooks")))] #[inline] pub fn clear_layer_cache_tags(&mut self) {}
    #[cfg(target_os = "windows")] pub fn clear_dx12_shader_cache(_: &rune_gpu::Device) -> usize { 0 }
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))] #[inline] pub fn precheck_layer_features(&mut self, _: &rune_gpu::Device, _: &[Instance]) {}

    // `backdrop_blur` fallbacks
    #[doc(hidden)]
    pub fn set_backdrop_filters(&mut self, filters: &[backdrop_blur::filter::BackdropFilterDraw]) {
        self.layers.pending_backdrop_filters.clear();
        self.layers.pending_backdrop_filters.extend_from_slice(filters);
        if !self.layers.pending_backdrop_filters.is_sorted_by_key(|f| f.instance) {
            self.layers.pending_backdrop_filters.sort_unstable_by_key(|f| f.instance);
        }
    }
    #[inline] pub(crate) fn root_blur_occluded(&self, _: u32, _: bool) -> bool { false }
    #[inline] pub fn has_backdrop_blur(&self) -> bool { false }
    #[inline] pub fn has_backdrop_blur_at(&self, _: u32) -> bool { false }
    #[inline] pub fn is_backdrop_blur_single_batch(&self) -> bool { false }
    #[inline] pub fn backdrop_blur_pyramid_epoch(&self) -> Option<u64> { None }
    #[inline] pub fn has_cached_backdrop_blur(&self, _: u32, _: rune_gpu::TextureFormat, _: u64) -> bool { false }
    #[inline] pub fn prepare_backdrop_blur(&mut self, _: &rune_gpu::Device, _: &rune_gpu::Queue, _: &[Instance], _: (u32, u32), _: bool, _: bool, _: bool) {}
    #[inline] pub fn draw_backdrop_blur(&self, _: &mut ActivePass<'_, '_>, _: rune_gpu::TextureFormat, _: u32, _: &Instance, _: Option<usize>, _: u32) {}
    #[inline] pub(crate) fn root_pass_clear_bits(&self, _: &rune_gpu::TextureView, _: &rune_gpu::LoadOp<rune_gpu::Color>, _: &Range<u32>, _: bool) -> Option<[u64; 4]> { None }
    #[inline] pub(crate) fn whole_pass_cached_blur_epoch(&self, _: &rune_gpu::TextureView, _: rune_gpu::TextureFormat, _: &rune_gpu::LoadOp<rune_gpu::Color>, _: &Range<u32>, _: bool) -> Option<u64> { None }
    #[inline] pub(crate) fn record_backdrop_blur_read(&self, _: &mut rune_gpu::CommandEncoder) {}

    // `effect_backdrop` fallbacks
    #[doc(hidden)]
    pub fn set_effect_backdrops(&mut self, draws: &[crate::EffectBackdropDraw]) {
        if self.layers.effect_backdrops.pending.as_slice() == draws { return; }
        self.layers.effect_backdrops.pending.clear();
        self.layers.effect_backdrops.pending.extend_from_slice(draws);
        if !self.layers.effect_backdrops.pending.is_sorted_by_key(|d| d.at) {
            self.layers.effect_backdrops.pending.sort_unstable_by_key(|d| d.at);
        }
    }
    #[inline] pub(crate) fn effect_backdrop_at(&self, at: u32) -> Option<&crate::EffectBackdropDraw> {
        let pending = &self.layers.effect_backdrops.pending;
        let idx = pending.binary_search_by_key(&at, |d| d.at).ok()?;
        pending.get(idx)
    }
    #[inline] pub(crate) fn effect_backdrop_batch_at(&self, _: u32) -> Option<u32> { None }
    #[inline] pub(crate) fn prepare_effect_backdrops(&mut self, _: &[Instance], _: (u32, u32)) {
        self.layers.effect_backdrops.planned.clear();
    }

    // `effect_warm` fallbacks
    #[inline] pub fn set_prewarm_effects(&mut self, effects: impl Into<super::PrewarmEffects>) { self.effect_warm.set_wanted(effects.into()); }
    #[doc(hidden)] #[inline] pub fn set_prewarm_effects_if_hooked(&mut self, effects: super::PrewarmEffects) { self.effect_warm.set_wanted(effects); }
    #[inline] pub fn prewarm_effects(&self) -> super::PrewarmEffects { self.effect_warm.wanted }
    #[doc(hidden)] #[inline] pub fn warm_backdrop_blur_pipelines(&mut self, _: &rune_gpu::Device, _: bool) {}
    #[doc(hidden)] #[inline] pub fn web_effect_warm_context(&self) -> crate::effect_warm::WebEffectWarmContext { crate::effect_warm::WebEffectWarmContext }
    #[doc(hidden)] #[inline] pub fn web_async_prewarm_effects(&self) -> super::PrewarmEffects { super::PrewarmEffects::NONE }
    #[inline]
    pub fn warm_effects(&mut self, device: &rune_gpu::Device) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.is_host_lost_or_terminal_failed() { return; }
            #[cfg(target_os = "android")]
            if self.defer_effects_for_android_windfoil(device) { return; }
            self.warm_element_shaders(device);
            self.take_pinned();
            self.maybe_drop_startup_shader_modules(device);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = device;
    }
    #[inline] pub fn poll_effect_warm(&mut self) {}
    #[inline] pub fn harvest_warmed_feature(&mut self, _: &rune_gpu::Device, _: crate::breaker::Feature) -> Option<crate::breaker::Verdict> { None }
    #[cfg(not(target_arch = "wasm32"))] #[inline] pub(crate) fn try_harvest_warmed_blur_atlas(&mut self, _: &rune_gpu::Device) -> bool { false }
    #[inline] pub fn harvest_warmed_backdrop_blur(&mut self) -> Option<backdrop_blur::WarmedBackdropBlur> { None }
    #[cfg(not(target_arch = "wasm32"))] #[inline] pub(crate) fn built_effects(&self) -> super::PrewarmEffects { super::PrewarmEffects::NONE }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn maybe_drop_startup_shader_modules(&mut self, _: &rune_gpu::Device) {
        if !self.effect_warm.startup_dropped && self.pinned.is_some() && !self.pinned_building.is_building() {
            self.effect_warm.startup_dropped = true;
            self.drop_shader_modules();
        }
    }
    #[doc(hidden)] #[cfg(not(target_arch = "wasm32"))] #[inline] pub fn bench_trigger_effect_warm(&mut self, device: &rune_gpu::Device) { self.warm_effects(device); }
    #[doc(hidden)] #[cfg(not(target_arch = "wasm32"))] #[inline] pub fn bench_wait_effect_warm(&mut self) {}
    #[doc(hidden)] #[cfg(not(target_arch = "wasm32"))] #[inline] pub fn bench_wait_pinned(&mut self) { self.wait_pinned(); }
    #[doc(hidden)] #[cfg(not(target_arch = "wasm32"))] #[inline] pub fn bench_effect_warm_timing(&self) -> std::sync::Arc<std::sync::Mutex<Option<(f64, f64)>>> { self.effect_warm.timing.clone() }
    #[doc(hidden)] #[cfg(not(target_arch = "wasm32"))] #[inline] pub fn bench_calibrate_cpu_clock() { #[cfg(windows)] crate::host::calibrate_cpu_clock(); }

    pub fn layer_composite_pipeline(&self, format: rune_gpu::TextureFormat) -> &rune_gpu::RenderPipeline {
        if format == self.format && let Some(p) = self.pinned.as_deref().and_then(|p| p.get(variant::PINNED_SLOT_LAYER)).and_then(Option::as_ref) {
            return p;
        }
        self.extra.iter().find(|(f, _)| *f == format).map_or(&self.pipeline, |(_, p)| p)
    }

    #[inline]
    pub fn draw_layer_range(&self, pass: &mut ActivePass<'_, '_>, format: rune_gpu::TextureFormat, range: Range<u32>, target: Option<usize>, hook: &mut EffectBackdropHook<'_>) {
        self.draw_plain(pass, format, range.clone(), target, range.end == self.count, hook);
    }

    pub fn validate_layer_range(&self, range: &Range<u32>) {
        assert!(range.start <= self.count && range.end <= self.count, "draw_range {range:?} exceeds instance count {}", self.count);
    }

    #[inline]
    pub(crate) fn draw_culled_layer_runs(&self, pass: &mut ActivePass<'_, '_>, format: rune_gpu::TextureFormat, runs: &[Range<u32>], hook: &mut EffectBackdropHook<'_>, _: &mut Vec<usize>) {
        for run in runs { self.draw_plain(pass, format, run.clone(), None, run.end == self.count, hook); }
    }

    #[inline]
    pub(crate) fn prepare_frame_layers(&mut self, _: &rune_gpu::Device, _: &rune_gpu::Queue, _: &[Instance], viewport: (u32, u32), _: &rune_staging::Staging, _: &mut dyn GlyphAtlas, _: bool, _: bool, _: Option<usize>, _: bool, _: u64) {
        self.layers.viewport = viewport;
    }

    #[inline] pub(crate) fn prepare_layer_shader_impl(&mut self, _: &rune_gpu::Device, _: &rune_staging::Staging, _: usize, _: usize, _: [f32; 4]) {}
    #[inline] pub(crate) fn check_layer_shaders_impl(&mut self, _: &rune_gpu::Device) {}

    #[inline]
    pub fn prepare_layers_inner(&mut self, _: &rune_gpu::Device, _: &rune_gpu::Queue, _: &[Instance], viewport: (u32, u32), _: bool) {
        self.layers.viewport = viewport;
    }

    pub fn sync_effect_slices(
        &mut self, shaders: &[element_shader::ElementShaderDraw], masks: &[mask::LayerMaskDraw],
        motion_blurs: &[motion_blur::LayerMotionBlurDraw], scroll_fade_blurs: &[scroll_fade_blur::LayerScrollFadeBlurDraw],
        drop_shadows: &[drop_shadow::LayerDropShadowDraw], backdrop_filters: &[backdrop_blur::BackdropFilterDraw],
    ) {
        if self.layers.pending_shaders.len() != shaders.len() || !self.layers.pending_shaders.iter().zip(shaders).all(|(a, b)| element_shader_eq(a, b)) {
            self.set_element_shaders(shaders);
        }
        if self.layers.pending_masks.as_slice() != masks { self.set_layer_masks(masks); }
        if self.layers.pending_motion_blurs.as_slice() != motion_blurs { self.set_layer_motion_blurs(motion_blurs); }
        if self.layers.pending_scroll_fade_blurs.as_slice() != scroll_fade_blurs { self.set_layer_scroll_fade_blurs(scroll_fade_blurs); }
        if self.layers.pending_drop_shadows.as_slice() != drop_shadows { self.set_layer_drop_shadows(drop_shadows); }
        if self.layers.pending_backdrop_filters.as_slice() != backdrop_filters { self.set_backdrop_filters(backdrop_filters); }
    }

    pub fn set_cache_budget(&mut self, bytes: u64) { self.layers.budget_sync = BudgetSync::Explicit; self.layers.cache_budget = bytes; }
    pub fn cache_budget(&self) -> u64 {
        match self.layers.budget_sync {
            BudgetSync::Default(applied) if self.layers.cache_budget == applied => {
                default_cache_budget_for_bpp(self.layer_format().block_copy_size(None).map_or(BUDGET_REF_BPP, u64::from))
            }
            _ => self.layers.cache_budget,
        }
    }

    pub fn invalidate_layer_format(&mut self, old_layer_fmt: rune_gpu::TextureFormat) {
        self.disarm_pose();
        self.layers.element_shaders = None;
        self.element_shader_worker.cancel_pending();
        if !self.layers.is_explicit_format(old_layer_fmt) {
            self.extra.retain(|(f, _)| *f != old_layer_fmt);
            if old_layer_fmt != self.format { self.backdrops.retain(|bd| bd.format != old_layer_fmt); }
        }
        self.invalidate_damage();
        self.backdrop_blur = None;
        self.effect_warm.shader_changed();
        self.breakers.reset_all();
        self.sync_layers_and_staging_gauges();
    }

    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    pub fn report_pools(&self) {
        static POOLS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
        static ONCE: std::sync::Once = std::sync::Once::new();
        let tb = crate::residency::texture_logical_bytes;
        let pool = |name: &str, ts: &mut dyn Iterator<Item = u64>| {
            let (n, bytes) = ts.fold((0, 0), |(n, b), x| (n + 1, b + x));
            format!("{name} {n} {bytes}\n")
        };
        let (mut img_n, mut img_b) = (0usize, 0u64);
        self.for_each_unique_image_texture(|_, t| { img_n += 1; img_b += tb(t); });
        *POOLS.lock().unwrap_or_else(|e| e.into_inner()) = [
            "layer-live 0 0\nlayer-cache-live 0 0\nlayer-retained 0 0\nlayer-spare 0 0\n".into(),
            pool("backdrops", &mut self.backdrops.iter().map(|b| tb(&b.texture))),
            pool("glyph-atlas", &mut std::iter::once(self.atlas.as_ref()).chain(self.atlas_pages.iter().map(|p| p.0.as_ref())).map(tb)),
            format!("image-pages {img_n} {img_b}\n"),
            self.format_residency_pools(),
        ].concat();
        ONCE.call_once(|| procwatch::alloc::sites::contribute("rune-gpu", || POOLS.lock().unwrap_or_else(|e| e.into_inner()).clone()));
    }

    pub fn backdrop_frame(&self, (vw, vh): (u32, u32), _: bool) -> ([u32; 2], [u32; 2]) {
        if self.effects.iter().any(|(_, i)| i.kind() != Some(Kind::BackdropBlur) && i.params[0] != 0.0) {
            return ([0, 0], [vw.max(1), vh.max(1)]);
        }
        ([0, 0], [pass::BACKDROP_STEP, pass::BACKDROP_STEP])
    }

    pub fn prepare_backdrops(&mut self, device: &rune_gpu::Device, viewport: (u32, u32), cull_root_blurs: bool) {
        if self.effects.is_empty() && self.backdrops.is_empty() { self.backdrop_used = false; return; }
        let main_used = self.effects.iter().any(|(_, i)| i.kind() != Some(Kind::BackdropBlur) && i.params[0] != 0.0);
        self.backdrop_used = main_used;
        let (main_format, layer_fmt) = (self.format, self.layer_format());
        let explicit_layer_target = self.layers.is_explicit_format(layer_fmt);
        if main_used {
            let (origin, size) = self.backdrop_frame(viewport, cull_root_blurs);
            self.ensure_backdrop(device, main_format, origin, size);
            for index in 0..self.extra.len() {
                let fmt = self.extra[index].0;
                if fmt != layer_fmt || explicit_layer_target { self.ensure_backdrop(device, fmt, origin, size); }
            }
        }
        let extra = &self.extra;
        self.backdrops.retain_mut(|bd| {
            let is_main_extra = (bd.format != layer_fmt || explicit_layer_target) && extra.iter().any(|(f, _)| *f == bd.format);
            (main_used && (bd.format == main_format || is_main_extra))
                || bd.retention.step(pass::BackdropRetentionEvent::Unused) == pass::BackdropRetentionEffect::Keep
        });
    }

    pub fn drop_shader_modules(&mut self) {
        if let Some(cache) = self.shader_cache_for_trim() { cache.drop_shader_modules(); }
        self.apply_shader_purge(ShaderEffect::Purge);
    }

    fn shader_cache_for_trim(&self) -> Option<crate::pipelines::cache::CacheHandle> {
        #[cfg(not(target_arch = "wasm32"))] { self.pipeline_cache.as_ref()?.upgrade() }
        #[cfg(target_arch = "wasm32")] { crate::pipelines::cache::for_device(&self.live_device_for_trim()?) }
    }

    fn apply_shader_purge(&mut self, effect: ShaderEffect) { if effect != ShaderEffect::Keep { self.shader = None; } }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn release_pipeline_cache(&mut self) {
        #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
        if let Some(cache) = self.pipeline_cache.as_ref().and_then(std::sync::Weak::upgrade) { cache.release_disk_cache(); }
        #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
        if let Some(device) = self.live_device_for_trim() { rune_gpu::metal::drop_builtin_shader_library(&device); }
        self.trim_metal_spares_at_rest();
    }

    pub fn give_back(&mut self, all: bool, _: &mut HashMap<u64, u64>, images: &ImageAtlas) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        let released_damage = if all { self.release_damage_retained() } else { self.trim_damage_idle() };
        #[cfg(target_arch = "wasm32")]
        let released_damage = if all { let had = self.retained_damage_residency().is_some(); self.release_damage_copy(); had } else { false };
        self.release_gpu_timer();
        if all {
            if images.is_gpu_budget_active() {
                let _ = self.reset_drawn_frame_buffers_for_give_back();
                self.prune_images(images);
            } else {
                self.clear_images();
                #[cfg(not(target_arch = "wasm32"))]
                let _ = crate::upload::worker::evict_stale_for_device(self.device_key.as_u64(), &std::collections::HashSet::new(), rune_core::time::now(), crate::upload::worker::REST_EVICT_STALE_AGE);
            }
            #[cfg(not(target_arch = "wasm32"))] self.cancel_lcd_build();
            self.uploads.give_back_rect();
            self.uploads.give_back_instances();
        } else {
            self.prune_images(images);
            #[cfg(not(target_arch = "wasm32"))]
            if !images.is_gpu_budget_active() {
                let keep = images.active_gpu_slot_ptrs();
                let _ = crate::upload::worker::evict_stale_for_device(self.device_key.as_u64(), &keep, rune_core::time::now(), crate::upload::worker::REST_EVICT_STALE_AGE);
            }
            self.uploads.shrink_idle();
            #[cfg(not(target_arch = "wasm32"))] self.clear_damage_loop_units();
        }
        self.backdrops.clear();
        self.backdrop_blur = None;
        crate::upload::drain_pending_head_drops();
        self.shrink_idle_text_textures();
        if !all { self.uploads.trim_oversized(); }
        self.disarm_pose();
        self.trim_unused_surfaces();
        #[cfg(not(target_arch = "wasm32"))] { self.reap_lcd_workers(); self.reap_compact_glyph_workers(); }
        self.drop_shader_modules();
        #[cfg(not(target_arch = "wasm32"))] self.release_pipeline_cache();
        self.sync_layers_and_staging_gauges();
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))] self.report_pools();
        released_damage
    }

    pub fn trim_unused(&mut self, _: &mut HashMap<u64, u64>, images: &ImageAtlas) {
        let now = rune_core::time::now();
        self.trim_damage_active_at(now);
        let _ = self.trim_unfocused_resources(now);
        self.prune_images(images);
        #[cfg(not(target_arch = "wasm32"))]
        if !images.is_gpu_budget_active() && !self.uploads.block_images.standalone_textures.is_empty() {
            crate::upload::worker::touch_active_for_device(self.device_key.as_u64(), &images.active_gpu_slot_ptrs(), now);
        }
        if !self.backdrop_used { self.backdrops.clear(); }
        else { self.backdrops.retain(|bd| bd.retention == pass::BackdropRetention::Active); }
        self.backdrop_blur = None;
        self.shrink_idle_text_textures();
        self.disarm_pose();
        self.uploads.trim_oversized();
        #[cfg(not(target_arch = "wasm32"))] let startup_settled = self.pinned.is_some() && !self.pinned_building.is_building();
        #[cfg(target_arch = "wasm32")] let startup_settled = true;
        if startup_settled && let Some(cache) = self.shader_cache_for_trim() {
            cache.trim_shader_modules(now, |effect| self.apply_shader_purge(effect));
        }
        let demoted = self.uploads.trim_unused_shadow(now);
        #[cfg(not(target_arch = "wasm32"))] if demoted { self.clear_damage_loop_units(); }
        #[cfg(target_arch = "wasm32")] let _ = demoted;
        self.trim_unused_surfaces();
        #[cfg(not(target_arch = "wasm32"))] { self.reap_lcd_workers(); self.reap_compact_glyph_workers(); }
        self.trim_unused_volatile_at_rest();
        self.sync_layers_and_staging_gauges();
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))] self.report_pools();
    }

    pub fn trim_uploads(&self) { self.uploads.trim(); self.sync_staging_cpu_gauge(); }
    pub fn has_oversized_uploads_in_flight(&self) -> bool { self.uploads.has_oversized_in_flight() }

    #[inline]
    pub fn sync_staging_cpu_gauge(&self) {
        if !procwatch::gauges_enabled() { return; }
        let staging_cpu = self.uploads.staging.as_ref().map_or(0, rune_staging::Staging::cpu_heap_bytes)
            .saturating_add(self.uploads.frame_writes.as_ref().map_or(0, rune_staging::Staging::cpu_heap_bytes));
        self.layers.staging_cpu_gauge.lock().unwrap_or_else(|e| e.into_inner()).set(staging_cpu);
    }
    #[inline] pub fn sync_layers_and_staging_gauges(&mut self) { self.sync_staging_cpu_gauge(); }

    pub fn collect_layer_surface_residency(&self, tally: &mut LayerTally<'_>, _: &mut OwnerResidency) {
        if let Some((dmg_bytes, dmg_count, current)) = self.retained_damage_residency_with_count() {
            let used = if current { dmg_bytes } else { 0 };
            if current && cfg!(target_arch = "wasm32") { tally.add_pinned(C::RetainedDamage, dmg_bytes, used, dmg_count); }
            else { tally.add_evictable(C::RetainedDamage, dmg_bytes, used, dmg_count); }
        }
    }
}