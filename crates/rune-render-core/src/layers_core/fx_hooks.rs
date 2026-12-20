//! Zero-`unsafe` backend slot traits and lazy `OnceLock` bootstrap hooks decoupling core renderer
//! state ([`super::LayersCore`], [`crate::Renderer`], [`crate::WarmRenderer`]) from concrete FX
//! implementations (`layers`, `backdrop_blur`, `effect_warm`).
//!
//! Companion hook tables ([`FxMakeHooks`]) are always published before the primary
//! [`FxBootstrap`] handle so any reader observing a registered bootstrap also observes the
//! companion table via `OnceLock`'s release-acquire ordering.

#![forbid(unsafe_code)]

mod defaults;
mod renderer;

use std::any::Any;
use std::sync::OnceLock;

#[doc(hidden)]
pub use defaults::{
    DEFAULT_FX_BOOTSTRAP, DEFAULT_FX_BREAKER_HOOKS, DEFAULT_FX_MAKE_HOOKS,
    DEFAULT_RENDERER_FX_HOOKS,
};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use defaults::DEFAULT_FX_WINDFOIL_WARM_HOOKS;
#[doc(hidden)]
pub use renderer::RendererFxHooks;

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

/// Borrowed view of the five core pending effect-draw slices passed into FX hazard/signature
/// helpers so callers can split-borrow sibling fields of [`super::LayersCore`] alongside `fx`.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct PendingEffectSlices<'a> {
    pub shaders: &'a [rune_paint::ElementShaderDraw],
    pub masks: &'a [rune_paint::LayerMaskDraw],
    pub motion_blurs: &'a [rune_paint::LayerMotionBlurDraw],
    pub drop_shadows: &'a [rune_paint::LayerDropShadowDraw],
    pub scroll_fade_blurs: &'a [rune_paint::LayerScrollFadeBlurDraw],
}

/// Type-erased offscreen-layer FX state owned behind [`super::LayersCore::fx`].
#[doc(hidden)]
pub trait LayersFxBackend: Any + FxSend {
    fn as_any(&self) -> &dyn Any;

    fn as_any_mut(&mut self) -> &mut dyn Any;

    fn has_targets(&self) -> bool;

    fn has_any_targets(&self) -> bool;

    fn has_spares(&self) -> bool;

    #[cfg(feature = "media")]
    fn has_materialized_targets(&self) -> bool;

    fn target_image_bind(&self, index: usize, page: usize) -> &rune_gpu::BindGroup;

    fn target_glyph_bind(
        &self,
        index: usize,
        page: usize,
    ) -> (Option<&rune_gpu::BindGroup>, &rune_gpu::BindGroup);

    fn clear_blend_and_affine(&mut self);

    #[cfg(feature = "media")]
    fn invalidate_for_changed_surfaces(&mut self, changed: &[u32]);

    fn in_place(&self) -> bool;

    fn plan_is_empty(&self) -> bool;

    fn plan_guard_matches(&self, instance_len: usize) -> bool;

    fn has_pending_cache_renders(&self) -> bool;

    fn has_ready_pose_targets(
        &self,
        format: rune_gpu::TextureFormat,
        instance_count: u32,
        require_encoded: bool,
    ) -> bool;

    fn chrome_quads_outside_isolated_layers(&self, plan: &rune_present::PosePlan) -> bool;

    fn plan_disjoint_from_pose_range(&self, retained_start: usize, retained_end: usize) -> bool;

    fn transform_edges_to_screen(
        &self,
        start: usize,
        edges: [f32; 4],
        include_self_blur: bool,
    ) -> Option<[f32; 4]>;

    fn enclosing_layer_sig_for_instance(
        &self,
        pending: PendingEffectSlices<'_>,
        at: u32,
    ) -> Option<Option<crate::hash_bits::EnclosingLayerSig>>;

    fn trim_spare(&mut self, limit: u64, max_targets: usize);

    fn drop_effect_shader_modules(&mut self);

    fn tick_retained_age(&mut self);

    fn invalidate_caches_for_image_page(&mut self, page: usize);

    fn prune_stale_image_bindings(&mut self, pb: &mut super::page_bindings::PageBindings);

    fn prune_stale_glyph_bindings(&mut self, pb: &mut super::page_bindings::PageBindings);

    fn bump_image_page_content_targets(&mut self, page: usize);

    fn on_atlas_content_bump(&mut self);

    fn on_image_content_bump(&mut self);

    fn clear_images_targets(&mut self);

    fn on_upload_loss(&mut self);

    fn layer_step_at(&self, begin: u32) -> Option<rune_paint::backdrop_math::LayerStep>;

    fn sync_cpu_gauge(&mut self, core_bytes: usize);

    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    fn clear_all(&mut self);
}

/// Type-erased `El::backdrop_blur` pyramid and filter state owned behind
/// `Option<Box<dyn BackdropBlurBackend>>`.
#[doc(hidden)]
pub trait BackdropBlurBackend: Any + FxSend {
    fn as_any(&self) -> &dyn Any;

    fn as_any_mut(&mut self) -> &mut dyn Any;

    fn is_idle(&self) -> bool;

    fn residency_bytes(&self) -> (u64, u32, u64, u64, u32);

    fn gpu_resource_bytes(&self) -> (u64, u32, u64, u32);

    fn has_backdrop_binding(&self, format: rune_gpu::TextureFormat) -> bool;

    fn bind_backdrop(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        view: &rune_gpu::TextureView,
    );

    fn unbind_backdrop(&mut self, format: rune_gpu::TextureFormat);

    fn ensure_composite(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat);

    fn drop_pyramid(&mut self);

    fn give_back(&mut self);

    fn drop_shader_module(&mut self);

    fn invalidate_prefix_sig(&mut self);

    fn mark_white_unloaded(&mut self);
}

/// Type-erased background effect-pipeline prewarming state owned behind [`EffectWarmSlot::fx`].
#[doc(hidden)]
pub trait EffectWarmBackend: Any + FxSend {
    fn as_any(&self) -> &dyn Any;

    fn as_any_mut(&mut self) -> &mut dyn Any;

    fn wanted(&self) -> PrewarmEffects;

    fn set_wanted(&mut self, wanted: PrewarmEffects);

    fn shader_changed(&mut self);

    fn is_settled_for_trim(&self) -> bool;
}

/// Core slot holding requested [`PrewarmEffects`] and the lazily attached FX prewarming backend.
#[doc(hidden)]
#[derive(Default)]
pub struct EffectWarmSlot {
    pub wanted: PrewarmEffects,
    #[cfg(not(target_arch = "wasm32"))]
    pub consumed: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub startup_dropped: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub timing: std::sync::Arc<std::sync::Mutex<Option<(f64, f64)>>>,
    pub fx: Option<Box<dyn EffectWarmBackend>>,
}

impl EffectWarmSlot {
    #[inline]
    pub fn effective_wanted(&self) -> PrewarmEffects {
        self.fx
            .as_deref()
            .map_or(self.wanted, EffectWarmBackend::wanted)
    }

    #[inline]
    pub fn set_wanted(&mut self, wanted: PrewarmEffects) {
        if self.wanted == wanted {
            if let Some(fx) = &mut self.fx {
                fx.set_wanted(wanted);
            }
            return;
        }
        self.wanted = wanted;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.consumed = false;
            self.startup_dropped = false;
        }
        if let Some(fx) = &mut self.fx {
            fx.set_wanted(wanted);
        }
    }

    #[inline]
    pub fn shader_changed(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.consumed = false;
            self.startup_dropped = false;
        }
        if let Some(fx) = &mut self.fx {
            fx.shader_changed();
        }
    }

    #[inline]
    pub fn is_settled_for_trim(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.fx
                .as_deref()
                .map_or(self.consumed, EffectWarmBackend::is_settled_for_trim)
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.fx
                .as_deref()
                .is_none_or(EffectWarmBackend::is_settled_for_trim)
        }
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

/// Type-erased bundle of chained warmed effect pipelines stored on `WindfoilWarmCoordinator`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub trait ErasedWarmedEffects: Any + Send {
    fn is_empty(&self) -> bool;
    fn prune(&mut self, built: PrewarmEffects, blur_atlas: bool);
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send>;
}

/// Chained warmed effects retained on `WindfoilWarmCoordinator` until a renderer adopts Windfoil
/// and installs them into its effect-warming state.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub struct RetainedWarmedEffects {
    pub format: rune_gpu::TextureFormat,
    pub layer_format: rune_gpu::TextureFormat,
    pub effects: Box<dyn ErasedWarmedEffects>,
}

/// Copyable snapshot of effect-warming configuration passed to the background Windfoil worker so
/// effect pipelines warm directly against Windfoil's 7-binding layout on an idle renderer without
/// requiring a subsequent user frame or interaction.
#[cfg(all(not(target_arch = "wasm32"), any(target_os = "android", test, feature = "test-hooks")))]
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct DeferredEffectPlan {
    pub wanted: PrewarmEffects,
    pub format: rune_gpu::TextureFormat,
    pub layer_format: rune_gpu::TextureFormat,
    pub prefer_backdrop_blit: bool,
    pub observer_id: Option<u64>,
}

/// Companion hook table for on-demand WGSL shader-compilation entry points (`regen_dxbc`,
/// `first_use`) and auxiliary Vulkan shader fingerprint inputs.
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
    pub make_backdrop_blur: fn(
        &rune_gpu::Device,
        &rune_gpu::BindGroupLayout,
        crate::pipelines::cache::UberKey,
        rune_gpu::TextureFormat,
        rune_gpu::TextureFormat,
    ),
    pub make_backdrop_filter: fn(
        &rune_gpu::Device,
        &rune_gpu::BindGroupLayout,
        crate::pipelines::cache::UberKey,
        rune_gpu::TextureFormat,
    ),
    pub make_blur_atlas: fn(
        &rune_gpu::Device,
        &rune_gpu::BindGroupLayout,
        crate::pipelines::cache::UberKey,
        rune_gpu::TextureFormat,
        rune_gpu::TextureFormat,
    ),
    pub make_layer_blur: fn(&rune_gpu::Device, rune_gpu::TextureFormat),
    pub make_layer_effects_builtins: fn(
        &rune_gpu::Device,
        &rune_gpu::BindGroupLayout,
        crate::pipelines::cache::UberKey,
        rune_gpu::TextureFormat,
        rune_gpu::TextureFormat,
        bool,
    ),
    #[cfg(any(
        target_os = "android",
        target_os = "linux",
        target_os = "macos",
        target_os = "windows",
        all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
    ))]
    pub fx_shader_sources: fn() -> &'static [&'static str],
    #[cfg(any(test, feature = "test-hooks"))]
    pub init_test_fx_slots: fn(&mut EffectWarmSlot, &mut super::LayersCore),
}

/// Companion hook table bridging `breaker` to optional FX layer-blur and blur-atlas pipeline
/// validation, caching, and reset callbacks without naming concrete FX types.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct FxBreakerHooks {
    pub layer_effects_active: fn() -> bool,
    pub build_blur_atlas: fn(&mut crate::Renderer, &rune_gpu::Device),
    pub clear_blur_atlas_all: fn(&mut crate::Renderer),
    pub cache_validated_blur_atlas: fn(&crate::Renderer, &rune_gpu::Device),
    pub build_layer_blur:
        fn(&mut crate::Renderer, &rune_gpu::Device, rune_gpu::TextureFormat, bool),
    pub cache_layer_blur: fn(
        &crate::Renderer,
        &crate::pipelines::cache::DevicePipelineCache,
        rune_gpu::TextureFormat,
    ),
}

/// Companion hook table bridging `variant::windfoil_warm` to optional FX chained effect warming
/// and retained-effect harvest without naming concrete `effect_warm` types.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct FxWindfoilWarmHooks {
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    pub run_chained: fn(
        rune_gpu::Device,
        &crate::variant::Built,
        crate::pipelines::cache::UberKey,
        DeferredEffectPlan,
        &std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Option<RetainedWarmedEffects>,
    pub can_harvest: fn(&crate::Renderer) -> bool,
    pub install_retained:
        fn(&mut crate::Renderer, Box<dyn ErasedWarmedEffects>, PrewarmEffects) -> bool,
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
static FX_BREAKER_HOOKS: OnceLock<FxBreakerHooks> = OnceLock::new();
#[cfg(not(target_arch = "wasm32"))]
static FX_WINDFOIL_WARM_HOOKS: OnceLock<FxWindfoilWarmHooks> = OnceLock::new();
static FX_RENDERER_HOOKS: OnceLock<RendererFxHooks> = OnceLock::new();
static FX_BOOTSTRAP: OnceLock<FxBootstrap> = OnceLock::new();
static FX_BOOTSTRAP_LOADER: OnceLock<fn()> = OnceLock::new();

/// Registers the lazy `fn()` loader that installs the FX companion hook tables and primary
/// [`FxBootstrap`] handle on first demand (first caller wins). Safe to call from pre-main native
/// constructors because it stores only a static function pointer into a `OnceLock`.
#[doc(hidden)]
#[inline]
pub fn register_fx_bootstrap_loader(loader: fn()) {
    FX_BOOTSTRAP_LOADER.set(loader).ok();
}

/// Invokes the registered FX bootstrap loader once if [`FX_BOOTSTRAP`] is not yet populated.
#[doc(hidden)]
#[inline]
pub fn ensure_fx_bootstrap() {
    if FX_BOOTSTRAP.get().is_none() {
        ensure_fx_bootstrap_cold();
    }
}

#[cold]
#[inline(never)]
fn ensure_fx_bootstrap_cold() {
    if let Some(loader) = FX_BOOTSTRAP_LOADER.get() {
        loader();
    }
}

/// Publishes the companion [`FxMakeHooks`] table (first caller wins).
#[inline]
pub fn register_fx_make_hooks(hooks: FxMakeHooks) {
    FX_MAKE_HOOKS.set(hooks).ok();
}

/// Publishes the companion [`FxBreakerHooks`] table (first caller wins). Always call before
/// publishing the primary [`FxBootstrap`] handle or activating layer isolation hooks.
#[doc(hidden)]
#[inline]
pub fn register_fx_breaker_hooks(hooks: FxBreakerHooks) {
    FX_BREAKER_HOOKS.set(hooks).ok();
}

/// Publishes the companion [`FxWindfoilWarmHooks`] table (first caller wins). Always call before
/// publishing the primary [`FxBootstrap`] handle or activating effect-warm hooks.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[inline]
pub fn register_fx_windfoil_warm_hooks(hooks: FxWindfoilWarmHooks) {
    FX_WINDFOIL_WARM_HOOKS.set(hooks).ok();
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

/// Returns the registered companion [`FxBreakerHooks`] table, if installed.
#[doc(hidden)]
#[inline]
pub fn fx_breaker_hooks() -> Option<&'static FxBreakerHooks> {
    FX_BREAKER_HOOKS.get()
}

/// Returns the registered companion [`FxWindfoilWarmHooks`] table, if installed.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[inline]
pub fn fx_windfoil_warm_hooks() -> Option<&'static FxWindfoilWarmHooks> {
    FX_WINDFOIL_WARM_HOOKS.get()
}

/// Publishes the companion [`RendererFxHooks`] table (first caller wins). Always call before
/// publishing the primary [`FxBootstrap`] handle.
#[doc(hidden)]
#[inline]
pub fn register_fx_renderer_hooks(hooks: RendererFxHooks) {
    FX_RENDERER_HOOKS.set(hooks).ok();
}

#[cfg(test)]
rune_core::tls::thread_local! {
    static REFUSE_FX_RENDERER_HOOKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Tests: forces [`has_fx_renderer_hooks`] to return `false` (and [`renderer_hooks`] to return
/// [`DEFAULT_RENDERER_FX_HOOKS`]) on the current thread, restoring the prior state on unwind.
#[cfg(test)]
pub(crate) fn with_fx_renderer_hooks_refused<R>(f: impl FnOnce() -> R) -> R {
    struct Guard(bool);
    impl Drop for Guard {
        fn drop(&mut self) {
            REFUSE_FX_RENDERER_HOOKS.with(|c| c.set(self.0));
        }
    }
    let _guard = Guard(REFUSE_FX_RENDERER_HOOKS.with(|c| c.replace(true)));
    f()
}

/// Returns whether concrete [`RendererFxHooks`] are installed, lazily invoking
/// [`crate::ensure_fx_bootstrap`] on a miss without poisoning the `OnceLock`.
#[inline]
pub(crate) fn has_fx_renderer_hooks() -> bool {
    #[cfg(test)]
    if REFUSE_FX_RENDERER_HOOKS.with(std::cell::Cell::get) {
        return false;
    }
    FX_RENDERER_HOOKS.get().is_some() || has_fx_renderer_hooks_cold()
}

#[cold]
#[inline(never)]
fn has_fx_renderer_hooks_cold() -> bool {
    crate::ensure_fx_bootstrap();
    FX_RENDERER_HOOKS.get().is_some()
}

/// Returns the registered [`RendererFxHooks`] table, lazily invoking
/// [`crate::ensure_fx_bootstrap`] on the cold path without poisoning the `OnceLock` on a miss,
/// and falling back to [`DEFAULT_RENDERER_FX_HOOKS`] when unregistered (or `layer-effects` is off).
#[doc(hidden)]
#[inline(always)]
pub fn renderer_hooks() -> &'static RendererFxHooks {
    #[cfg(test)]
    if REFUSE_FX_RENDERER_HOOKS.with(std::cell::Cell::get) {
        return &defaults::DEFAULT_RENDERER_FX_HOOKS_REF;
    }
    if let Some(h) = FX_RENDERER_HOOKS.get() {
        return h;
    }
    renderer_hooks_cold()
}

#[cold]
#[inline(never)]
fn renderer_hooks_cold() -> &'static RendererFxHooks {
    crate::ensure_fx_bootstrap();
    FX_RENDERER_HOOKS
        .get()
        .unwrap_or(&defaults::DEFAULT_RENDERER_FX_HOOKS_REF)
}

/// Returns whether the lazy backdrop-blur hook is active without eagerly registering it.
#[inline(always)]
pub(crate) fn backdrop_blur_active() -> bool {
    (renderer_hooks().backdrop_blur_active)()
}

/// Returns whether the lazy shader-backed layer-effects hook is active without eagerly registering it.
#[inline(always)]
pub(crate) fn layer_shader_effects_active() -> bool {
    (renderer_hooks().layer_shader_effects_active)()
}

/// Lazily registers isolation-only offscreen layer hooks if an FX provider is installed.
#[inline]
#[doc(hidden)]
pub fn register_layer_isolation() {
    crate::ensure_fx_bootstrap();
    if let Some(b) = fx_bootstrap() {
        (b.register_layer_isolation)();
    }
}

/// Lazily registers isolation and shader-backed layer-effect hooks if an FX provider is installed.
#[inline]
#[doc(hidden)]
pub fn register_layer_shader_effects() {
    crate::ensure_fx_bootstrap();
    if let Some(b) = fx_bootstrap() {
        (b.register_layer_shader_effects)();
    }
}

/// Lazily registers backdrop-blur hooks if an FX provider is installed.
#[inline]
#[doc(hidden)]
pub fn register_backdrop_blur() {
    crate::ensure_fx_bootstrap();
    if let Some(b) = fx_bootstrap() {
        (b.register_backdrop_blur)();
    }
}

/// Lazily registers background effect-warm hooks if an FX provider is installed.
#[inline]
#[doc(hidden)]
pub fn register_effect_warm() {
    crate::ensure_fx_bootstrap();
    if let Some(b) = fx_bootstrap() {
        (b.register_effect_warm)();
    }
}

/// Returns the registered primary [`FxBootstrap`] handle, if installed.
#[inline]
pub fn fx_bootstrap() -> Option<&'static FxBootstrap> {
    FX_BOOTSTRAP.get()
}