//! Zero-`unsafe` backend slot traits and lazy `OnceLock` bootstrap hooks decoupling core renderer
//! state ([`super::LayersCore`], [`crate::Renderer`], [`crate::WarmRenderer`]) from concrete FX
//! implementations (`layers`, `backdrop_blur`, `effect_warm`).
//!
//! Companion hook tables ([`FxMakeHooks`]) are always published before the primary
//! [`FxBootstrap`] handle so any reader observing a registered bootstrap also observes the
//! companion table via `OnceLock`'s release-acquire ordering.

#![forbid(unsafe_code)]

use std::any::Any;
use std::sync::OnceLock;

use super::prewarm::PrewarmEffects;

/// Conditional `Send` bound matching [`crate::WarmRenderer`]'s cross-thread contract (`warm.rs`):
/// required on all native targets (Linux, Windows, macOS, iOS, Android) and relaxed on `wasm32`
/// where WebGPU handles wrap `!Send` `Rc` references.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub trait FxSend: Send {}

#[cfg(not(target_arch = "wasm32"))]
impl<T: Send + ?Sized> FxSend for T {}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub trait FxSend {}

#[cfg(target_arch = "wasm32")]
impl<T: ?Sized> FxSend for T {}

/// Per-target group-0 bind groups mirrored for zero-vtable `draw_plain` lookup.
pub struct TargetBinds {
    pub base: rune_gpu::BindGroup,
    pub images: Vec<Option<rune_gpu::BindGroup>>,
    pub glyphs: Vec<Option<rune_gpu::BindGroup>>,
}

impl TargetBinds {
    #[inline]
    pub fn invalidate_render_reuse(&mut self) {}
}

/// Type-erased offscreen-layer FX state owned behind [`super::LayersCore::fx`].
pub trait LayersFxBackend: Any + FxSend {
    fn as_any(&self) -> &dyn Any;

    fn as_any_mut(&mut self) -> &mut dyn Any;

    fn has_targets(&self) -> bool;

    fn has_any_targets(&self) -> bool;

    fn has_spares(&self) -> bool;

    fn in_place(&self) -> bool;

    fn has_pending_cache_renders(&self) -> bool;

    fn trim_spare(&mut self, limit: u64);

    fn drop_effect_shader_modules(&mut self);

    fn tick_retained_age(&mut self);

    fn invalidate_caches_for_image_page(&mut self, page: usize);

    fn prune_stale_image_bindings(&mut self);

    fn prune_stale_glyph_bindings(&mut self);

    fn bump_image_page_content_targets(&mut self, page: usize);

    fn clear_images_targets(&mut self);

    fn layer_step_at(&self, begin: u32) -> Option<rune_paint::backdrop_math::LayerStep>;

    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    fn clear_all(&mut self);
}

/// Type-erased `El::backdrop_blur` pyramid and filter state owned behind
/// `Option<Box<dyn BackdropBlurBackend>>`.
pub trait BackdropBlurBackend: Any + FxSend {
    fn as_any(&self) -> &dyn Any;

    fn as_any_mut(&mut self) -> &mut dyn Any;

    fn is_idle(&self) -> bool;

    fn residency_bytes(&self) -> (u64, u32, u64, u64, u32);

    fn gpu_resource_bytes(&self) -> (u64, u32, u64, u32);

    fn has_backdrop_binding(&self, format: rune_gpu::TextureFormat) -> bool;

    fn invalidate_prefix_sig(&mut self);

    fn mark_white_unloaded(&mut self);
}

/// Type-erased background effect-pipeline prewarming state owned behind [`EffectWarmSlot::fx`].
pub trait EffectWarmBackend: Any + FxSend {
    fn as_any(&self) -> &dyn Any;

    fn as_any_mut(&mut self) -> &mut dyn Any;

    fn set_wanted(&mut self, wanted: PrewarmEffects);

    fn shader_changed(&mut self);

    fn is_settled_for_trim(&self) -> bool;
}

/// Core slot holding requested [`PrewarmEffects`] and the lazily attached FX prewarming backend.
#[derive(Default)]
pub struct EffectWarmSlot {
    pub wanted: PrewarmEffects,
    #[cfg(not(target_arch = "wasm32"))]
    pub startup_dropped: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub timing: std::sync::Arc<std::sync::Mutex<Option<(f64, f64)>>>,
    pub fx: Option<Box<dyn EffectWarmBackend>>,
}

impl EffectWarmSlot {
    #[inline]
    pub fn set_wanted(&mut self, wanted: PrewarmEffects) {
        self.wanted = wanted;
        if let Some(fx) = &mut self.fx {
            fx.set_wanted(wanted);
        }
    }

    #[inline]
    pub fn shader_changed(&mut self) {
        if let Some(fx) = &mut self.fx {
            fx.shader_changed();
        }
    }

    #[inline]
    pub fn is_settled_for_trim(&self) -> bool {
        self.fx
            .as_deref()
            .is_none_or(EffectWarmBackend::is_settled_for_trim)
    }

    #[inline]
    pub fn fx_ref<T: EffectWarmBackend>(&self) -> Option<&T> {
        self.fx.as_deref()?.as_any().downcast_ref::<T>()
    }

    #[inline]
    pub fn fx_mut<T: EffectWarmBackend>(&mut self) -> Option<&mut T> {
        self.fx.as_deref_mut()?.as_any_mut().downcast_mut::<T>()
    }

    #[inline]
    pub fn fx_or_insert_with<T: EffectWarmBackend>(&mut self, init: impl FnOnce() -> T) -> &mut T {
        if !self.fx.as_deref().is_some_and(|b| b.as_any().is::<T>()) {
            self.fx = Some(Box::new(init()));
        }
        self.fx
            .as_deref_mut()
            .and_then(|b| b.as_any_mut().downcast_mut::<T>())
            .expect("just inserted EffectWarmBackend of type T")
    }
}

#[cfg(not(target_arch = "wasm32"))]
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<Option<Box<dyn LayersFxBackend>>>();
    assert_send::<Option<Box<dyn BackdropBlurBackend>>>();
    assert_send::<EffectWarmSlot>();
};

/// Companion hook table for on-demand WGSL shader-compilation entry points (`regen_dxbc`).
#[derive(Clone, Copy)]
pub struct FxMakeHooks {
    pub make_backdrop_filter_composite:
        fn(&rune_gpu::Device, &rune_gpu::BindGroupLayout, rune_gpu::TextureFormat),
    pub make_affine_layer:
        fn(&rune_gpu::Device, &rune_gpu::BindGroupLayout, rune_gpu::TextureFormat),
    pub make_layer_mask:
        fn(&rune_gpu::Device, &rune_gpu::BindGroupLayout, rune_gpu::TextureFormat),
    pub make_scroll_fade_blur_pass1: fn(&rune_gpu::Device, rune_gpu::TextureFormat),
    pub make_scroll_fade_blur_composite:
        fn(&rune_gpu::Device, &rune_gpu::BindGroupLayout, rune_gpu::TextureFormat),
    pub make_drop_shadow_alpha_blur: fn(&rune_gpu::Device),
    pub make_drop_shadow_composite:
        fn(&rune_gpu::Device, &rune_gpu::BindGroupLayout, rune_gpu::TextureFormat),
    pub make_cutout: fn(&rune_gpu::Device, &rune_gpu::BindGroupLayout, rune_gpu::TextureFormat),
    pub make_motion_blur:
        fn(&rune_gpu::Device, &rune_gpu::BindGroupLayout, rune_gpu::TextureFormat),
}

/// Primary FX lazy-registration bootstrap callbacks published by the FX crate/module.
#[derive(Clone, Copy)]
pub struct FxBootstrap {
    pub register_layer_isolation: fn(),
    pub register_layer_shader_effects: fn(),
    pub register_backdrop_blur: fn(),
    pub register_effect_warm: fn(),
}

static FX_MAKE_HOOKS: OnceLock<FxMakeHooks> = OnceLock::new();
static FX_BOOTSTRAP: OnceLock<FxBootstrap> = OnceLock::new();

/// Publishes the companion [`FxMakeHooks`] table (first caller wins).
#[inline]
pub fn register_fx_make_hooks(hooks: FxMakeHooks) {
    FX_MAKE_HOOKS.set(hooks).ok();
}

/// Publishes the companion [`FxMakeHooks`] table **before** the primary [`FxBootstrap`] handle
/// (first caller wins for each slot).
#[inline]
pub fn register_fx_bootstrap(bootstrap: FxBootstrap, make_hooks: FxMakeHooks) {
    FX_MAKE_HOOKS.set(make_hooks).ok();
    FX_BOOTSTRAP.set(bootstrap).ok();
}

/// Returns the registered companion [`FxMakeHooks`] table, if installed.
#[inline]
pub fn fx_make_hooks() -> Option<&'static FxMakeHooks> {
    FX_MAKE_HOOKS.get()
}

/// Returns the registered primary [`FxBootstrap`] handle, if installed.
#[inline]
pub fn fx_bootstrap() -> Option<&'static FxBootstrap> {
    FX_BOOTSTRAP.get()
}