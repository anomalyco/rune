//! Crate-local extension trait registry for all FX `Renderer` implementations.
//!
//! Each FX submodule implements its own `*FxExt` trait for `crate::Renderer` so no inherent
//! `impl Renderer` block remains outside core `rune-render` (avoiding Rust E0116 once FX splits
//! into `rune-render-fx`). Thin inherent forwarders live in `crate::layers_core::fwd`.

pub(crate) use crate::backdrop_blur::draw::BackdropBlurDrawFxExt;
pub(crate) use crate::backdrop_blur::prefix::BackdropBlurPrefixFxExt;
pub(crate) use crate::effect_backdrop::EffectBackdropFxExt;
pub(crate) use crate::effect_warm::EffectWarmFxExt;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use crate::effect_warm::hooks::EffectWarmHooks2FxExt;
pub(crate) use crate::effect_warm::hooks::EffectWarmHooksFxExt;
pub(crate) use crate::effect_warm::web::EffectWarmWebFxExt;
pub(crate) use crate::effect_warm::worker::EffectWarmWorkerFxExt;
pub(crate) use crate::layers::affine::LayersAffineFxExt;
pub(crate) use crate::layers::bindings::rebind::LayersBindingsRebindFxExt;
pub(crate) use crate::layers::blur_atlas::encode::LayersBlurAtlasEncodeFxExt;
pub(crate) use crate::layers::blur_atlas::gpu::LayersBlurAtlasGpuFxExt;
pub(crate) use crate::layers::blur_atlas::plan::LayersBlurAtlasPlanFxExt;
pub(crate) use crate::layers::blur_atlas::rebind::LayersBlurAtlasRebindFxExt;
pub(crate) use crate::layers::cutout::LayersCutoutFxExt;
pub(crate) use crate::layers::descriptor::LayersDescriptorFxExt;
pub(crate) use crate::layers::drop_shadow::encode::LayersDropShadowEncodeFxExt;
pub(crate) use crate::layers::drop_shadow::gpu::LayersDropShadowGpuFxExt;
pub(crate) use crate::layers::encode::LayersEncodeFxExt;
pub(crate) use crate::layers::filter::LayersFilterFxExt;
pub(crate) use crate::layers::LayersFxExt;
pub(crate) use crate::layers::hooks::LayersHooksFxExt;
pub(crate) use crate::layers::mask::LayersMaskFxExt;
pub(crate) use crate::layers::motion_blur::gpu::LayersMotionBlurGpuFxExt;
pub(crate) use crate::layers::prepare::LayersPrepareFxExt;
pub(crate) use crate::layers::rest::LayersRestFxExt;
pub(crate) use crate::layers::rest::residency::LayersRestResidencyFxExt;
pub(crate) use crate::layers::rest::spare::LayersRestSpare2FxExt;
pub(crate) use crate::layers::rest::spare::LayersRestSpareFxExt;
pub(crate) use crate::layers::scan::LayersScanFxExt;
pub(crate) use crate::layers::scan::keep::LayersScanKeepFxExt;
pub(crate) use crate::layers::scan::reuse::LayersScanReuseFxExt;
pub(crate) use crate::layers::scroll_fade_blur::encode::LayersScrollFadeBlurEncodeFxExt;
pub(crate) use crate::layers::scroll_fade_blur::gpu::LayersScrollFadeBlurGpuFxExt;
pub(crate) use crate::layers::tiles::gpu::draw::LayersTilesGpuDrawFxExt;
pub(crate) use crate::layers::tiles::gpu::LayersTilesGpuFxExt;
pub(crate) use crate::layers::tiles::over_budget::LayersTilesOverBudgetFxExt;
