//! Embedded FX WGSL shader sources and precompiled DX12 pass metadata (`5` FX `.wgsl` files,
//! `11` pre-minified `wasm32` inline FX WGSL constants across `8` modules — `9` of them plus all
//! `5` file-backed shaders replaced by `"b3:<64-hex>"` sentinels on lean native builds — and `33`
//! FX stage keys in `effects_dx12.dxbc` across `14` standalone, paired, and inline passes).
//!
//! When `uber-shaders` (or `test`) is enabled, constants come directly from `fx_wgsl_gen.rs.inc`
//! (verified byte-for-byte by `fx_wgsl_gen_tests`); when disabled, the local `flat_core_stub`
//! supplies matching empty constants so `Uber::FlatCore` builds skip `fx_wgsl_gen.rs.inc`
//! completely.

#![forbid(unsafe_code)]
#![cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]

#[cfg(any(feature = "uber-shaders", test))]
use crate::uber_wgsl::{REQUIRE_PRECOMPILED_SHADERS, fnv1a_64_lf};

#[cfg(any(feature = "uber-shaders", test))]
include!("fx_wgsl_gen.rs.inc");

#[cfg(not(any(feature = "uber-shaders", test)))]
mod flat_core_stub {
    macro_rules! empty_strs {
        ($($name:ident),* $(,)?) => {
            $(pub(crate) const $name: &str = "";)*
        };
    }

    #[cfg(target_os = "windows")]
    macro_rules! empty_dxbc_pairs {
        ($($name:ident),* $(,)?) => {
            $(pub(crate) const $name: [&str; 2] = [""; 2];)*
        };
    }

    empty_strs!(
        AFFINE,
        BACKDROP_BLUR,
        BACKDROP_COMPOSITE,
        BACKDROP_FILTER_COMPOSITE,
        BLUR_ATLAS,
        BLUR_ATLAS_COMPOSITE,
        CUTOUT,
        DROP_SHADOW_ALPHA_BLUR,
        DROP_SHADOW_COMPOSITE,
        LAYER_BLUR,
        LAYER_MASK,
        MOTION_BLUR,
        SCROLL_FADE_BLUR_COMPOSITE_BODY,
        SCROLL_FADE_BLUR_PASS1_BODY,
    );

    #[cfg(target_arch = "wasm32")]
    empty_strs!(
        LAYER_FILTER,
        SCROLL_FADE_BLUR_PROGRESSIVE_GAUSSIAN,
    );

    #[cfg(target_os = "windows")]
    pub(crate) const BACKDROP_BLUR_DXBC_KEYS: [&str; 3] = [""; 3];
    #[cfg(target_os = "windows")]
    pub(crate) const LAYER_BLUR_FS_DXBC_KEYS: [&str; 5] = [""; 5];
    #[cfg(target_os = "windows")]
    pub(crate) const LAYER_BLUR_VS_DXBC_KEY: &str = "";

    #[cfg(target_os = "windows")]
    empty_dxbc_pairs!(
        AFFINE_DXBC_KEYS,
        BACKDROP_COMPOSITE_DXBC_KEYS,
        BACKDROP_FILTER_COMPOSITE_DXBC_KEYS,
        BLUR_ATLAS_COMPOSITE_DXBC_KEYS,
        BLUR_ATLAS_DXBC_KEYS,
        CUTOUT_DXBC_KEYS,
        DROP_SHADOW_ALPHA_BLUR_DXBC_KEYS,
        DROP_SHADOW_COMPOSITE_DXBC_KEYS,
        LAYER_MASK_DXBC_KEYS,
        MOTION_BLUR_DXBC_KEYS,
        SCROLL_FADE_BLUR_COMPOSITE_DXBC_KEYS,
        SCROLL_FADE_BLUR_PASS1_DXBC_KEYS,
    );

    #[cfg(target_os = "windows")]
    empty_strs!(
        BLUR_ATLAS_COMPOSITE_WGSL_BLAKE3,
        BLUR_ATLAS_WGSL_BLAKE3,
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
        target_os = "macos",
        target_os = "windows",
        all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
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

/// Returns `body` unchanged on lean native builds (where it already holds a pre-hashed
/// `"b3:<64-hex>"` sentinel covering `clip.wgsl` + `body`), or `clip.wgsl` + `body` otherwise.
#[inline]
pub(crate) fn clip_with(body: &str) -> String {
    crate::uber_wgsl::lean_native_select!(
        lean => body.to_owned(),
        full => [crate::CLIP_WGSL, "\n", body].concat(),
    )
}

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
        crate::uber_wgsl::lean_native_select!(
            lean => BLUR_ATLAS_COMPOSITE,
            full => {
                static BLUR_ATLAS_COMP: std::sync::OnceLock<String> = std::sync::OnceLock::new();
                BLUR_ATLAS_COMP
                    .get_or_init(|| [crate::CLIP_WGSL, "\n", BLUR_ATLAS_COMPOSITE].concat())
                    .as_str()
            },
        )
    }
}
