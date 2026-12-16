//! Lazy `OnceLock` dispatch table for offscreen layer isolation, blur, blur-atlas, cutout,
//! affine/perspective transform, linear mask, motion blur, scroll-fade blur, drop shadow, and
//! tiled cache passes (`crates/rune-render/src/layers/**` and `layer_blur.rs`).
//!
//! Plain flat frames (`hello-lean`, `launch-floor`) never register `LAYER_EFFECTS_HOOK`, so
//! Thin LTO folds `LAYER_EFFECTS_HOOK.get()` to `None` and dead-strips the offscreen layer
//! planner, encoder, pools, and WGSL shaders cleanly while preserving 100% `Renderer` API and
//! struct-layout compatibility.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;

use super::Layers;
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks")))]
use crate::breaker;
use crate::layer_blur;
use crate::{ActivePass, EffectBackdropHook, GlyphAtlas, Instance, Renderer, backdrop_blur};

/// Dispatch table for all offscreen layer-effect passes, pool trims, and warm builders.
#[allow(clippy::type_complexity)]
pub(crate) struct LayerEffectsHooks {
    pub(crate) prepare_frame_layers: fn(
        &mut Renderer,
        &rune_gpu::Device,
        &rune_gpu::Queue,
        &[Instance],
        (u32, u32),
        &rune_staging::Staging,
        &mut dyn GlyphAtlas,
        bool,
        bool,
        Option<usize>,
        bool,
        u64,
    ),
    pub(crate) prepare_layers_inner:
        fn(&mut Renderer, &rune_gpu::Device, &rune_gpu::Queue, &[Instance], (u32, u32), bool),
    pub(crate) encode_layers_timed_for_rects: fn(
        &Renderer,
        &mut rune_gpu::CommandEncoder,
        Option<&rune_gpu::RenderPassTimestampWrites<'_>>,
        &mut EffectBackdropHook<'_>,
        Option<&[[u32; 4]]>,
    ) -> bool,
    pub(crate) draw_layer_range: fn(
        &Renderer,
        &mut ActivePass<'_, '_>,
        rune_gpu::TextureFormat,
        Range<u32>,
        Option<usize>,
        &mut EffectBackdropHook<'_>,
    ),
    pub(crate) draw_culled_layer_runs: fn(
        &Renderer,
        &mut ActivePass<'_, '_>,
        rune_gpu::TextureFormat,
        &[Range<u32>],
        &mut EffectBackdropHook<'_>,
        &mut Vec<usize>,
    ),
    pub(crate) add_layer_format: fn(&mut Renderer, &rune_gpu::Device, rune_gpu::TextureFormat),
    pub(crate) ensure_cutout_format: fn(&mut Renderer, &rune_gpu::Device, rune_gpu::TextureFormat),
    pub(crate) drop_layer_pipelines: fn(&mut Renderer, bool),
    pub(crate) drop_layer_blur: fn(&mut Renderer),
    pub(crate) drop_effect_shader_modules: fn(&mut Layers),
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    pub(crate) clear_all: fn(&mut Layers),
    pub(crate) invalidate_layer_format_layers: fn(&mut Renderer),
    pub(crate) give_back_layers_pre: fn(&mut Renderer, bool, bool, &mut HashMap<u64, u64>),
    pub(crate) give_back_layers_post: fn(&mut Renderer, bool),
    pub(crate) trim_unused_layers_pre: fn(&mut Renderer, &mut HashMap<u64, u64>),
    pub(crate) trim_unused_layers_post: fn(&mut Renderer, u64, bool),
    pub(crate) trim_spare: fn(&mut Layers, u64),
    pub(crate) trim_spare_to_warm: fn(&mut Renderer),
    pub(crate) trim_layer_slabs: fn(&mut Renderer),
    pub(crate) refresh_layer_bindings: fn(&mut Renderer, &rune_gpu::Device),
    pub(crate) sync_layers_cpu_gauge: fn(&mut Layers),
    pub(crate) bump_image_page_content_targets: fn(&mut Layers, usize),
    pub(crate) invalidate_caches_for_image_page: fn(&mut Layers, usize),
    pub(crate) prune_stale_image_bindings: fn(&mut Layers),
    pub(crate) prune_stale_glyph_bindings: fn(&mut Layers),
    pub(crate) clear_images_targets: fn(&mut Layers),
    pub(crate) layer_step_at: fn(&Layers, u32) -> Option<backdrop_blur::LayerStep>,
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
    pub(crate) precheck_layer_features: fn(&mut Renderer, &rune_gpu::Device, &[Instance]),
    pub(crate) new_layer_blur_uncached:
        fn(&rune_gpu::Device, rune_gpu::TextureFormat) -> layer_blur::Pipeline,
    pub(crate) build_blur_atlas_pipelines: fn(&mut Renderer, &rune_gpu::Device),
    pub(crate) clear_blur_atlas_all: fn(&mut Layers),
    pub(crate) prewarm_layer_blur_for_cache: fn(&crate::effect_warm::WebEffectWarmContext, &rune_gpu::Device),
    pub(crate) prewarm_blur_atlas_for_cache: fn(&crate::effect_warm::WebEffectWarmContext, &rune_gpu::Device),
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) build_layer_blur: fn(
        &rune_gpu::Device,
        rune_gpu::TextureFormat,
        #[cfg(any(test, feature = "test-hooks"))] Option<breaker::Feature>,
    ) -> Result<layer_blur::Pipeline, String>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) build_blur_atlas: fn(
        &rune_gpu::Device,
        &rune_gpu::BindGroupLayout,
        rune_gpu::TextureFormat,
        rune_gpu::TextureFormat,
        &dyn Fn() -> bool,
    ) -> Option<super::blur_atlas::BlurAtlasPipelines>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) build_affine: fn(
        &rune_gpu::Device,
        &rune_gpu::BindGroupLayout,
        crate::pipelines::cache::UberKey,
        rune_gpu::TextureFormat,
        rune_gpu::TextureFormat,
        &dyn Fn() -> bool,
    ) -> Option<super::affine::AffinePipelines>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) build_mask: fn(
        &rune_gpu::Device,
        &rune_gpu::BindGroupLayout,
        crate::pipelines::cache::UberKey,
        rune_gpu::TextureFormat,
        rune_gpu::TextureFormat,
        &dyn Fn() -> bool,
    ) -> Option<super::mask::MaskPipelines>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) build_scroll_fade_blur:
        fn(
            &rune_gpu::Device,
            &rune_gpu::BindGroupLayout,
            crate::pipelines::cache::UberKey,
            rune_gpu::TextureFormat,
            rune_gpu::TextureFormat,
            &dyn Fn() -> bool,
        ) -> Option<super::scroll_fade_blur::ScrollFadeBlurPipelines>,
}

static LAYER_EFFECTS_HOOK: OnceLock<LayerEffectsHooks> = OnceLock::new();

/// Registers the offscreen layer-effect pass hooks once on first layer/effect use.
#[inline]
pub fn register_layer_effects() {
    if LAYER_EFFECTS_HOOK.get().is_some() {
        return;
    }
    register_layer_effects_cold();
}

#[cold]
#[inline(never)]
fn register_layer_effects_cold() {
    rune_gpu::register_effects_metallib();
    LAYER_EFFECTS_HOOK
        .set(LayerEffectsHooks {
            prepare_frame_layers: Renderer::prepare_frame_layers_impl,
            prepare_layers_inner: Renderer::prepare_layers_inner_impl,
            encode_layers_timed_for_rects: Renderer::encode_layers_timed_for_rects_impl,
            draw_layer_range: Renderer::draw_layer_range_impl,
            draw_culled_layer_runs: Renderer::draw_culled_layer_runs_impl,
            add_layer_format: Renderer::add_layer_format_impl,
            ensure_cutout_format: ensure_cutout_format_impl,
            drop_layer_pipelines: Renderer::drop_layer_pipelines_impl,
            drop_layer_blur: Renderer::drop_layer_blur_impl,
            drop_effect_shader_modules: Layers::drop_effect_shader_modules_impl,
            #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
            clear_all: Layers::clear_all_impl,
            invalidate_layer_format_layers: Renderer::invalidate_layer_format_layers_impl,
            give_back_layers_pre: Renderer::give_back_layers_pre_impl,
            give_back_layers_post: Renderer::give_back_layers_post_impl,
            trim_unused_layers_pre: Renderer::trim_unused_layers_pre_impl,
            trim_unused_layers_post: Renderer::trim_unused_layers_post_impl,
            trim_spare: Layers::trim_spare_impl,
            trim_spare_to_warm: Renderer::trim_spare_to_warm_impl,
            trim_layer_slabs: Renderer::trim_layer_slabs_impl,
            refresh_layer_bindings: Renderer::refresh_layer_bindings_impl,
            sync_layers_cpu_gauge: Layers::sync_cpu_gauge_impl,
            bump_image_page_content_targets: Layers::bump_image_page_content_targets_impl,
            invalidate_caches_for_image_page: Layers::invalidate_caches_for_image_page_impl,
            prune_stale_image_bindings: Layers::prune_stale_image_bindings_impl,
            prune_stale_glyph_bindings: Layers::prune_stale_glyph_bindings_impl,
            clear_images_targets: Layers::clear_images_targets_impl,
            layer_step_at: Layers::layer_step_at_impl,
            #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
            precheck_layer_features: Renderer::precheck_layer_features_impl,
            new_layer_blur_uncached: layer_blur::Pipeline::new_uncached_inner,
            build_blur_atlas_pipelines: Renderer::build_blur_atlas_pipelines_impl,
            clear_blur_atlas_all: clear_blur_atlas_all_impl,
            prewarm_layer_blur_for_cache: crate::effect_warm::WebEffectWarmContext::prewarm_layer_blur_impl,
            prewarm_blur_atlas_for_cache: crate::effect_warm::WebEffectWarmContext::prewarm_blur_atlas_impl,
            #[cfg(not(target_arch = "wasm32"))]
            build_layer_blur: crate::effect_warm::worker::build_layer_blur_impl,
            #[cfg(not(target_arch = "wasm32"))]
            build_blur_atlas: crate::effect_warm::worker::build_blur_atlas_impl,
            #[cfg(not(target_arch = "wasm32"))]
            build_affine: crate::effect_warm::worker::build_affine_impl,
            #[cfg(not(target_arch = "wasm32"))]
            build_mask: crate::effect_warm::worker::build_mask_impl,
            #[cfg(not(target_arch = "wasm32"))]
            build_scroll_fade_blur: crate::effect_warm::worker::build_scroll_fade_blur_impl,
        })
        .ok();
}

fn ensure_cutout_format_impl(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
) {
    if let Some(c) = &mut renderer.layers.cutout {
        c.ensure_for_format(device, format);
    }
}

fn clear_blur_atlas_all_impl(layers: &mut Layers) {
    layers.blur_atlas.clear_all();
}

/// Returns the registered layer-effects hooks, or `None` if no layer/effect entrypoint has run.
#[inline(always)]
pub(crate) fn get() -> Option<&'static LayerEffectsHooks> {
    LAYER_EFFECTS_HOOK.get()
}

/// Test-only inspection of whether `LAYER_EFFECTS_HOOK` has been registered.
#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub fn layer_effects_registered() -> bool {
    LAYER_EFFECTS_HOOK.get().is_some()
}

#[inline]
pub(crate) fn ensure_cutout_format(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
) {
    if renderer.layers.cutout.is_some()
        && let Some(h) = get()
    {
        (h.ensure_cutout_format)(renderer, device, format);
    }
}

impl Layers {
    /// Drops spare targets that individually exceed `limit` first, then the least recently used
    /// until the pool holds at most `limit` bytes.
    #[inline]
    pub fn trim_spare(&mut self, limit: u64) {
        if self.spare.is_empty() {
            return;
        }
        if let Some(h) = get() {
            (h.trim_spare)(self, limit);
        }
    }

    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    #[inline]
    pub fn clear_all(&mut self) {
        if let Some(h) = get() {
            (h.clear_all)(self);
        }
    }
}

impl Renderer {
    /// Drops the composite pipelines (`breaker`), and with `targets` every target, which no
    /// frame will draw into again.
    #[inline]
    pub fn drop_layer_pipelines(&mut self, targets: bool) {
        if let Some(h) = get() {
            (h.drop_layer_pipelines)(self, targets);
        }
    }

    /// Drops the layer blur's pipelines and every target's blur scratch (`breaker`).
    #[inline]
    pub fn drop_layer_blur(&mut self) {
        if let Some(h) = get() {
            (h.drop_layer_blur)(self);
        }
    }
}

#[cfg(test)]
#[path = "hooks_tests.rs"]
mod tests;
