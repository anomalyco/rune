//! Thin compatibility re-exports compiled only when `layer-effects` is disabled (outside tests).
//!
//! All POD types, constants, descriptor tracking, `PageBindings`, `EncodeTracker`, `policy`,
//! `slab::bind_group`, and `LayersCore` are re-exported directly from `rune_paint` and
//! `crate::layers_core` with zero duplicated definitions. FX-free `Renderer` fallback bodies live
//! in `crate::layers_core::fx_hooks::defaults` and are dispatched unconditionally via `super::fwd`.

#![forbid(unsafe_code)]
#![allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;

#[cfg(all(feature = "media", any(target_os = "windows", test, feature = "test-hooks")))]
use crate::Instance;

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
    #[allow(unused_imports)]
    #[doc(hidden)]
    pub use super::super::descriptor::{
        TrackedDescriptorTable, confirm_tracked_encoder, drop_tracked_encoder,
        register_tracked_encoder,
    };
}

pub mod slab {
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
    pub fn register_layer_isolation() {
        super::super::fx_hooks::register_layer_isolation();
    }

    #[inline]
    pub fn register_layer_shader_effects() {
        super::super::fx_hooks::register_layer_shader_effects();
    }

    #[inline]
    pub fn register_layer_effects() {
        super::super::fx_hooks::register_layer_shader_effects();
    }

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
