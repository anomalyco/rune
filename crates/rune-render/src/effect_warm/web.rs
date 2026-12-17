//! Browser WebGPU post-handover optional effect prewarming (`DevicePipelineCache` population).
//!
//! Extracted from `effect_warm.rs` so core WebGPU handover (`Renderer::try_new` + compact glyphs)
//! can hand over immediately and then warm requested optional effect pipelines (`ISOLATION`,
//! `PLUS_LIGHTER`, `BACKDROP_BLUR`, `LAYER_BLUR` + `BlurAtlas`) asynchronously into
//! `DevicePipelineCache` from a lightweight [`WebEffectWarmContext`] without constructing a second
//! `Renderer`.

use super::{DevicePipelineCacheFxExt, PrewarmEffects};
use crate::pipelines::cache;
use crate::{Blend, Renderer, backdrop_blur, dxbc, layer_blur, layers};

/// Default optional effect pipelines warmed asynchronously on browser WebGPU (`Isolation`,
/// `BackdropBlur`, and `LayerBlur` + `BlurAtlas`) after core handover so fades, blurs, and
/// popovers hit `DevicePipelineCache` instead of stalling the browser main thread synchronously.
pub const WEB_ASYNC_DEFAULT: PrewarmEffects = PrewarmEffects::ISOLATION
    .with(PrewarmEffects::BACKDROP_BLUR)
    .with(PrewarmEffects::LAYER_BLUR);

/// Resolves the optional effect pipelines to warm asynchronously on browser WebGPU after core
/// pipelines hand over.
///
/// When the app explicitly configured `App::prewarm_effects(...)` (`explicit == true`) or passed a
/// non-empty mask (`!requested.is_empty()`), that exact mask is honored — including
/// `PrewarmEffects::NONE` / `prewarm_effects(false)` to opt out completely. Otherwise, defaults to
/// [`WEB_ASYNC_DEFAULT`].
#[inline]
pub const fn resolve_web_prewarm_effects(
    requested: PrewarmEffects,
    explicit: bool,
) -> PrewarmEffects {
    if explicit || !requested.is_empty() {
        requested
    } else {
        WEB_ASYNC_DEFAULT
    }
}

/// Immutable pipeline descriptors and cloned GPU layout/shader handles extracted from a Pass-2
/// [`Renderer`] so detached post-handover effect warming on browser WebGPU can populate
/// `DevicePipelineCache` without constructing a second [`Renderer`] or allocating glyph atlases
/// and staging buffers.
#[derive(Clone)]
pub struct WebEffectWarmContext {
    format: rune_gpu::TextureFormat,
    layer_format: rune_gpu::TextureFormat,
    vertex_entry: &'static str,
    uber_key: cache::UberKey,
    layout: rune_gpu::PipelineLayout,
    bind_layout: rune_gpu::BindGroupLayout,
    shader: Option<dxbc::Shaders>,
}

impl WebEffectWarmContext {
    #[inline]
    pub fn format(&self) -> rune_gpu::TextureFormat {
        self.format
    }

    #[inline]
    pub fn layer_format(&self) -> rune_gpu::TextureFormat {
        self.layer_format
    }

    #[inline]
    pub fn vertex_entry(&self) -> &'static str {
        self.vertex_entry
    }

    #[inline]
    pub fn uber_key(&self) -> cache::UberKey {
        self.uber_key
    }

    fn prewarm_uber(&self, device: &rune_gpu::Device, effects: PrewarmEffects) {
        let layer_fmt = self.layer_format;
        let device_cache = cache::for_device(device);
        let mut shader = self.shader.clone();
        let mut ensure_uber = |fmt: rune_gpu::TextureFormat, entry: &'static str, blend: Blend| {
            let key = cache::UberPipelineKey {
                uber: self.uber_key,
                format: fmt,
                vertex_entry: entry,
                blend,
            };
            if device_cache
                .as_ref()
                .and_then(|c| c.get_uber_pipeline(key))
                .is_some()
            {
                return;
            }
            let (pipe, rebuilt) = Renderer::build_uber_pipeline_lazy(
                device,
                self.uber_key,
                &self.layout,
                &mut shader,
                fmt,
                entry,
                blend,
            );
            if rebuilt
                && let Some(s) = &shader
                && let Some(c) = &device_cache
            {
                c.set_uber_shader(self.uber_key, s.clone());
            }
            if let Some(c) = &device_cache {
                c.put_uber_pipeline(key, pipe);
            }
        };
        if effects.contains(PrewarmEffects::ISOLATION) {
            if layer_fmt != self.format {
                ensure_uber(layer_fmt, self.vertex_entry, Blend::SourceOver);
            }
            if self.vertex_entry != "vs" {
                ensure_uber(self.format, "vs", Blend::SourceOver);
                if layer_fmt != self.format {
                    ensure_uber(layer_fmt, "vs", Blend::SourceOver);
                }
            }
        }
        if effects.contains(PrewarmEffects::PLUS_LIGHTER) {
            ensure_uber(layer_fmt, self.vertex_entry, Blend::PlusLighter);
            if self.vertex_entry != "vs" {
                ensure_uber(layer_fmt, "vs", Blend::PlusLighter);
            }
        }
    }

    /// Populates `DevicePipelineCache` with isolated-layer uber pipelines (`PrewarmEffects::ISOLATION`),
    /// skipping any entry already cached by an earlier frame.
    pub fn prewarm_isolation(&self, device: &rune_gpu::Device) {
        self.prewarm_uber(device, PrewarmEffects::ISOLATION);
    }

    /// Populates `DevicePipelineCache` with additive uber pipelines (`PrewarmEffects::PLUS_LIGHTER`),
    /// skipping any entry already cached by an earlier frame.
    pub fn prewarm_plus_lighter(&self, device: &rune_gpu::Device) {
        self.prewarm_uber(device, PrewarmEffects::PLUS_LIGHTER);
    }

    /// Populates `DevicePipelineCache` with `BackdropBlur` pyramid and composite pipelines
    /// (`PrewarmEffects::BACKDROP_BLUR`), skipping if an earlier frame already cached them.
    pub fn prewarm_backdrop_blur(&self, device: &rune_gpu::Device) {
        backdrop_blur::register_backdrop_blur();
        if let Some(h) = backdrop_blur::hooks::get() {
            (h.prewarm_backdrop_blur_for_cache)(self, device);
        }
    }

    pub(crate) fn prewarm_backdrop_blur_impl(&self, device: &rune_gpu::Device) {
        if let Some(c) = cache::for_device(device)
            && self.is_backdrop_blur_cached(&c)
        {
            return;
        }
        let mut blur = backdrop_blur::WarmedBackdropBlur::new(
            device,
            &self.bind_layout,
            self.uber_key,
            self.layer_format,
        );
        blur.ensure_composite(device, self.format);
        if self.layer_format != self.format {
            blur.ensure_composite(device, self.layer_format);
        }
        blur.drop_shader_module();
    }

    /// Populates `DevicePipelineCache` with Gaussian layer-blur pipelines (`PrewarmEffects::LAYER_BLUR`),
    /// skipping if an earlier frame already cached them.
    pub fn prewarm_layer_blur(&self, device: &rune_gpu::Device) {
        layers::register_layer_shader_effects();
        if let Some(h) = layers::hooks::shader_effects() {
            (h.prewarm_layer_blur_for_cache)(self, device);
        }
    }

    pub(crate) fn prewarm_layer_blur_impl(&self, device: &rune_gpu::Device) {
        let _ = layer_blur::Pipeline::new(device, self.layer_format);
    }

    /// Populates `DevicePipelineCache` with `BlurAtlasPipelines` keyed by `(layer_format, format)`,
    /// dropping shader modules before caching and skipping if an earlier frame already cached them.
    pub fn prewarm_blur_atlas(&self, device: &rune_gpu::Device) {
        layers::register_layer_shader_effects();
        if let Some(h) = layers::hooks::shader_effects() {
            (h.prewarm_blur_atlas_for_cache)(self, device);
        }
    }

    pub(crate) fn prewarm_blur_atlas_impl(&self, device: &rune_gpu::Device) {
        let device_cache = cache::for_device(device);
        if device_cache
            .as_ref()
            .and_then(|c| c.get_blur_atlas(self.uber_key, self.layer_format, self.format))
            .is_some()
        {
            return;
        }
        let mut ba = layers::blur_atlas::BlurAtlasPipelines::new_with_key(
            device,
            &self.bind_layout,
            self.uber_key,
        );
        ba.ensure_blur(device, self.layer_format);
        ba.ensure_for_format(device, self.format);
        if self.layer_format != self.format {
            ba.ensure_for_format(device, self.layer_format);
        }
        ba.drop_shader_modules();
        if let Some(c) = &device_cache {
            c.put_blur_atlas(self.uber_key, self.layer_format, self.format, ba);
        }
    }

    /// Whether every isolated-layer uber pipeline for this context is already in `cache`.
    pub fn is_isolation_cached(&self, cache: &cache::DevicePipelineCache) -> bool {
        let has = |format, vertex_entry| {
            cache
                .get_uber_pipeline(cache::UberPipelineKey {
                    uber: self.uber_key,
                    format,
                    vertex_entry,
                    blend: Blend::SourceOver,
                })
                .is_some()
        };
        (self.layer_format == self.format || has(self.layer_format, self.vertex_entry))
            && (self.vertex_entry == "vs"
                || (has(self.format, "vs")
                    && (self.layer_format == self.format || has(self.layer_format, "vs"))))
    }

    /// Whether every `Blend::PlusLighter` uber pipeline for this context is already in `cache`.
    pub fn is_plus_lighter_cached(&self, cache: &cache::DevicePipelineCache) -> bool {
        let has = |vertex_entry| {
            cache
                .get_uber_pipeline(cache::UberPipelineKey {
                    uber: self.uber_key,
                    format: self.layer_format,
                    vertex_entry,
                    blend: Blend::PlusLighter,
                })
                .is_some()
        };
        has(self.vertex_entry) && (self.vertex_entry == "vs" || has("vs"))
    }

    /// Whether `BackdropBlur` base and composite pipelines for this context are already in `cache`.
    pub fn is_backdrop_blur_cached(&self, cache: &cache::DevicePipelineCache) -> bool {
        let precompiled = cache::pass_precompiled();
        cache.get_backdrop_blur_base(self.layer_format, precompiled).is_some()
            && cache.get_backdrop_composite_base(self.uber_key, precompiled).is_some()
            && cache
                .get_backdrop_composite_pipeline(self.uber_key, self.format, precompiled)
                .is_some()
            && (self.layer_format == self.format
                || cache
                    .get_backdrop_composite_pipeline(self.uber_key, self.layer_format, precompiled)
                    .is_some())
    }

    /// Whether `layer_blur::Pipeline` for this context's layer format is already in `cache`.
    pub fn is_layer_blur_cached(&self, cache: &cache::DevicePipelineCache) -> bool {
        cache.get_layer_blur(self.layer_format, cache::pass_precompiled()).is_some()
    }

    /// Whether `BlurAtlasPipelines` for this context's `(uber_key, layer_format, format)` is already in `cache`.
    pub fn is_blur_atlas_cached(&self, cache: &cache::DevicePipelineCache) -> bool {
        cache.get_blur_atlas(self.uber_key, self.layer_format, self.format).is_some()
    }

    /// Populates `DevicePipelineCache` for every enabled effect group in `effects` (including
    /// `BlurAtlasPipelines` when `LAYER_BLUR` is enabled).
    pub fn prewarm_effects(&self, device: &rune_gpu::Device, effects: PrewarmEffects) {
        if effects.contains(PrewarmEffects::ISOLATION) {
            self.prewarm_isolation(device);
        }
        if effects.contains(PrewarmEffects::PLUS_LIGHTER) {
            self.prewarm_plus_lighter(device);
        }
        if effects.contains(PrewarmEffects::BACKDROP_BLUR) {
            self.prewarm_backdrop_blur(device);
        }
        if effects.contains(PrewarmEffects::LAYER_BLUR) {
            self.prewarm_layer_blur(device);
            self.prewarm_blur_atlas(device);
        }
    }
}

impl EffectWarmWebFxExt for crate::Renderer {
    /// Extracts a lightweight [`WebEffectWarmContext`] from this renderer so detached post-handover
    /// WebGPU effect warming can populate `DevicePipelineCache` without constructing a second
    /// `Renderer`.
    fn web_effect_warm_context(&self) -> WebEffectWarmContext {
        WebEffectWarmContext {
            format: self.format,
            layer_format: self.layer_format(),
            vertex_entry: self.vertex_entry,
            uber_key: self.uber_key,
            layout: self.layout.clone(),
            bind_layout: self.bind_layout.clone(),
            shader: self.shader.clone(),
        }
    }

    /// Returns the optional effect pipelines to warm asynchronously on browser WebGPU.
    fn web_async_prewarm_effects(&self) -> PrewarmEffects {
        resolve_web_prewarm_effects(self.effect_warm.effective_wanted(), false)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait EffectWarmWebFxExt {
    fn web_effect_warm_context(&self) -> WebEffectWarmContext;
    fn web_async_prewarm_effects(&self) -> PrewarmEffects;
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "web_tests.rs"]
mod web_tests;
