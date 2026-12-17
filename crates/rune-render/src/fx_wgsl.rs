//! Embedded FX WGSL shader sources and precompiled DX12 pass metadata (`5` FX `.wgsl` files and
//! `33` FX `.dxbc` stage files across `14` standalone, paired, and inline passes).
//!
//! Mounted from `uber_wgsl` (`super`) until `rune-render-fx` splits into its own crate. When
//! `uber-shaders` (or `test`) is enabled, constants re-export the generated entries from
//! `uber_wgsl_gen.rs.inc` (verified byte-for-byte by `uber_wgsl_gen_tests`); when disabled, the
//! local `flat_core_stub` supplies matching empty constants so `Uber::FlatCore` builds skip
//! `uber_wgsl_gen.rs.inc` completely.

#![forbid(unsafe_code)]
#![cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]

#[cfg(any(feature = "uber-shaders", test))]
#[allow(unused_imports)]
pub(crate) use super::{
    BACKDROP_BLUR, BACKDROP_COMPOSITE, BLUR_ATLAS, BLUR_ATLAS_COMPOSITE, LAYER_BLUR,
};

#[cfg(all(any(feature = "uber-shaders", test), target_os = "windows"))]
pub(crate) use super::{
    AFFINE_DXBC_BYTES, AFFINE_FS_BLAKE3, AFFINE_VS_BLAKE3, BACKDROP_BLUR_DXBC_BYTES,
    BACKDROP_COMPOSITE_DXBC_BYTES, BACKDROP_FILTER_COMPOSITE_DXBC_BYTES,
    BACKDROP_FILTER_COMPOSITE_FS_BLAKE3, BACKDROP_FILTER_COMPOSITE_VS_BLAKE3,
    BLUR_ATLAS_COMPOSITE_DXBC_BYTES, BLUR_ATLAS_COMPOSITE_FS_BLAKE3,
    BLUR_ATLAS_COMPOSITE_VS_BLAKE3, BLUR_ATLAS_COMPOSITE_WGSL_BLAKE3, BLUR_ATLAS_DXBC_BYTES,
    BLUR_ATLAS_FS_BLAKE3, BLUR_ATLAS_VS_BLAKE3, BLUR_ATLAS_WGSL_BLAKE3, CUTOUT_DXBC_BYTES,
    CUTOUT_FS_BLAKE3, CUTOUT_VS_BLAKE3, DROP_SHADOW_ALPHA_BLUR_DXBC_BYTES,
    DROP_SHADOW_ALPHA_BLUR_FS_BLAKE3, DROP_SHADOW_ALPHA_BLUR_VS_BLAKE3,
    DROP_SHADOW_COMPOSITE_DXBC_BYTES, DROP_SHADOW_COMPOSITE_FS_BLAKE3,
    DROP_SHADOW_COMPOSITE_VS_BLAKE3, LAYER_BLUR_FS_DXBC_BYTES, LAYER_BLUR_VS_DXBC_BYTES,
    LAYER_MASK_DXBC_BYTES, LAYER_MASK_FS_BLAKE3, LAYER_MASK_VS_BLAKE3, MOTION_BLUR_DXBC_BYTES,
    MOTION_BLUR_FS_BLAKE3, MOTION_BLUR_VS_BLAKE3, SCROLL_FADE_BLUR_COMPOSITE_DXBC_BYTES,
    SCROLL_FADE_BLUR_COMPOSITE_FS_BLAKE3, SCROLL_FADE_BLUR_COMPOSITE_VS_BLAKE3,
    SCROLL_FADE_BLUR_PASS1_DXBC_BYTES, SCROLL_FADE_BLUR_PASS1_FS_BLAKE3,
    SCROLL_FADE_BLUR_PASS1_VS_BLAKE3,
};

#[cfg(not(any(feature = "uber-shaders", test)))]
mod flat_core_stub {
    #[cfg(target_os = "windows")]
    const EMPTY_BYTES: &[u8] = &[];

    macro_rules! empty_strs {
        ($($name:ident),* $(,)?) => {
            $(pub(crate) const $name: &str = "";)*
        };
    }

    #[cfg(target_os = "windows")]
    macro_rules! empty_dxbc_pairs {
        ($($name:ident),* $(,)?) => {
            $(pub(crate) const $name: [&[u8]; 2] = [EMPTY_BYTES; 2];)*
        };
    }

    empty_strs!(
        BACKDROP_BLUR,
        BACKDROP_COMPOSITE,
        BLUR_ATLAS,
        BLUR_ATLAS_COMPOSITE,
        LAYER_BLUR,
    );

    #[cfg(target_os = "windows")]
    pub(crate) const BACKDROP_BLUR_DXBC_BYTES: [&[u8]; 3] = [EMPTY_BYTES; 3];
    #[cfg(target_os = "windows")]
    pub(crate) const LAYER_BLUR_FS_DXBC_BYTES: [&[u8]; 5] = [EMPTY_BYTES; 5];
    #[cfg(target_os = "windows")]
    pub(crate) const LAYER_BLUR_VS_DXBC_BYTES: &[u8] = EMPTY_BYTES;

    #[cfg(target_os = "windows")]
    empty_dxbc_pairs!(
        AFFINE_DXBC_BYTES,
        BACKDROP_COMPOSITE_DXBC_BYTES,
        BACKDROP_FILTER_COMPOSITE_DXBC_BYTES,
        BLUR_ATLAS_COMPOSITE_DXBC_BYTES,
        BLUR_ATLAS_DXBC_BYTES,
        CUTOUT_DXBC_BYTES,
        DROP_SHADOW_ALPHA_BLUR_DXBC_BYTES,
        DROP_SHADOW_COMPOSITE_DXBC_BYTES,
        LAYER_MASK_DXBC_BYTES,
        MOTION_BLUR_DXBC_BYTES,
        SCROLL_FADE_BLUR_COMPOSITE_DXBC_BYTES,
        SCROLL_FADE_BLUR_PASS1_DXBC_BYTES,
    );

    #[cfg(target_os = "windows")]
    empty_strs!(
        AFFINE_FS_BLAKE3,
        AFFINE_VS_BLAKE3,
        BACKDROP_FILTER_COMPOSITE_FS_BLAKE3,
        BACKDROP_FILTER_COMPOSITE_VS_BLAKE3,
        BLUR_ATLAS_COMPOSITE_FS_BLAKE3,
        BLUR_ATLAS_COMPOSITE_VS_BLAKE3,
        BLUR_ATLAS_COMPOSITE_WGSL_BLAKE3,
        BLUR_ATLAS_FS_BLAKE3,
        BLUR_ATLAS_VS_BLAKE3,
        BLUR_ATLAS_WGSL_BLAKE3,
        CUTOUT_FS_BLAKE3,
        CUTOUT_VS_BLAKE3,
        DROP_SHADOW_ALPHA_BLUR_FS_BLAKE3,
        DROP_SHADOW_ALPHA_BLUR_VS_BLAKE3,
        DROP_SHADOW_COMPOSITE_FS_BLAKE3,
        DROP_SHADOW_COMPOSITE_VS_BLAKE3,
        LAYER_MASK_FS_BLAKE3,
        LAYER_MASK_VS_BLAKE3,
        MOTION_BLUR_FS_BLAKE3,
        MOTION_BLUR_VS_BLAKE3,
        SCROLL_FADE_BLUR_COMPOSITE_FS_BLAKE3,
        SCROLL_FADE_BLUR_COMPOSITE_VS_BLAKE3,
        SCROLL_FADE_BLUR_PASS1_FS_BLAKE3,
        SCROLL_FADE_BLUR_PASS1_VS_BLAKE3,
    );
}

#[cfg(not(any(feature = "uber-shaders", test)))]
#[allow(unused_imports)]
pub(crate) use flat_core_stub::*;

/// The five FX WGSL shader sources in auxiliary Vulkan pipeline-cache fingerprint order.
#[cfg(all(
    any(
        target_os = "android",
        target_os = "linux",
        all(test, not(target_arch = "wasm32")),
    ),
    any(feature = "uber-shaders", test),
))]
pub(crate) const SHADER_SOURCES: [&str; 5] = [
    LAYER_BLUR,
    BLUR_ATLAS,
    BLUR_ATLAS_COMPOSITE,
    BACKDROP_BLUR,
    BACKDROP_COMPOSITE,
];

/// Batched blur-atlas pass WGSL (`blur_atlas.wgsl`).
pub fn blur_atlas() -> &'static str {
    BLUR_ATLAS
}

/// Batched blur-atlas composite WGSL (`clip.wgsl` + `blur_atlas_composite.wgsl`).
pub fn blur_atlas_composite() -> &'static str {
    #[cfg(not(any(feature = "uber-shaders", test)))]
    {
        ""
    }
    #[cfg(any(feature = "uber-shaders", test))]
    {
        lean_native_select!(
            lean => BLUR_ATLAS_COMPOSITE,
            full => {
                static BLUR_ATLAS_COMP: std::sync::OnceLock<String> = std::sync::OnceLock::new();
                BLUR_ATLAS_COMP
                    .get_or_init(|| [super::CLIP, "\n", BLUR_ATLAS_COMPOSITE].concat())
                    .as_str()
            },
        )
    }
}
