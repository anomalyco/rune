//! Precompiled DX12 bytecode loaders for Rune's FX and offscreen-layer passes (`33` stages
//! across `14` standalone, paired, and inline passes resolved lazily from `rune-gpu`'s
//! `effects_dx12.dxbc` archive, with hashes recorded in `uber/fx_pass_dxbc_hash.rs`).
//!
//! Mounted from `dxbc::passes` and re-exported transparently until `rune-render-fx` splits into
//! its own crate.

#![forbid(unsafe_code)]

use rune_render_core::dxbc::{
    ABI_MATCHES, Shaders, WGSL, compiled_from, enabled, glyph_compact_ready, load_modules,
    load_paired_pass, paired_dxbc_pass,
};
use crate::fx_wgsl;

include!("../uber/fx_pass_dxbc_hash.rs");

#[cfg(any(feature = "uber-shaders", test))]
#[inline]
fn lookup_effects_dxbc(key: &str) -> Option<&'static [u8]> {
    if key.is_empty() {
        return None;
    }
    rune_gpu::register_effects_dxbc_library();
    rune_gpu::builtin_dxbc::lookup_builtin_dxbc_key(key)
}

#[cfg(not(any(feature = "uber-shaders", test)))]
#[inline]
fn lookup_effects_dxbc(_key: &str) -> Option<&'static [u8]> {
    None
}

#[inline]
fn lookup_effects_pair(keys: [&str; 2]) -> Option<[&'static [u8]; 2]> {
    Some([lookup_effects_dxbc(keys[0])?, lookup_effects_dxbc(keys[1])?])
}

/// Precompiled layer-blur vertex stage, resolved from `rune-gpu`'s lazy `effects_dx12.dxbc`.
pub fn layer_blur_vertex() -> Option<&'static [u8]> {
    lookup_effects_dxbc(fx_wgsl::LAYER_BLUR_VS_DXBC_KEY)
}

/// Precompiled layer-blur fragment stages in `layer_blur::MODES` order, resolved from
/// `rune-gpu`'s lazy `effects_dx12.dxbc`.
pub fn layer_blur_fragments() -> Option<[&'static [u8]; 5]> {
    let keys = fx_wgsl::LAYER_BLUR_FS_DXBC_KEYS;
    Some([
        lookup_effects_dxbc(keys[0])?,
        lookup_effects_dxbc(keys[1])?,
        lookup_effects_dxbc(keys[2])?,
        lookup_effects_dxbc(keys[3])?,
        lookup_effects_dxbc(keys[4])?,
    ])
}

/// Precompiled backdrop-blur stages (`[vs, fs_down, fs_up]`) from `effects_dx12.dxbc`.
pub fn backdrop_blur_blobs() -> Option<[&'static [u8]; 3]> {
    let keys = fx_wgsl::BACKDROP_BLUR_DXBC_KEYS;
    Some([
        lookup_effects_dxbc(keys[0])?,
        lookup_effects_dxbc(keys[1])?,
        lookup_effects_dxbc(keys[2])?,
    ])
}

/// Precompiled backdrop-blur composite stages (`[vs, fs]`) from `effects_dx12.dxbc`.
pub fn backdrop_composite_blobs() -> Option<[&'static [u8]; 2]> {
    lookup_effects_pair(fx_wgsl::BACKDROP_COMPOSITE_DXBC_KEYS)
}

/// The backdrop blur's down and up passes (render/backdrop_blur.rs): its vertex stage and its
/// `fs_down` and `fs_up` fragment stages, when they were compiled from `wgsl`.
pub fn backdrop_blur<T>(
    device: &rune_gpu::Device,
    wgsl: &str,
    make_pipelines: impl FnOnce(&[rune_gpu::ShaderModule]) -> T,
) -> Option<T> {
    if !enabled() {
        return None;
    }
    let [vs, fs_down, fs_up] = backdrop_blur_blobs()?;
    let blobs = [(vs, "vs"), (fs_down, "fs_down"), (fs_up, "fs_up")];
    load_modules(
        device,
        &blobs,
        "backdrop blur",
        || compiled_from(wgsl, BACKDROP_BLUR_DXBC_WGSL_BLAKE3, "backdrop blur"),
        WGSL,
        make_pipelines,
    )
}

/// The backdrop blur's composite stages, which bind the uber shader's group 0: when they were
/// compiled from `wgsl` and for this build's uber layout. Its pipelines are made per target format
/// later, each through [`crate::dxbc::checked`].
pub fn backdrop_composite(device: &rune_gpu::Device, wgsl: &str) -> Option<Shaders> {
    if !enabled() {
        return None;
    }
    let [vs, fs] = backdrop_composite_blobs()?;
    let fresh = || {
        ABI_MATCHES
            && compiled_from(
                wgsl,
                BACKDROP_COMPOSITE_DXBC_WGSL_BLAKE3,
                "backdrop blur composite",
            )
    };
    load_modules(
        device,
        &[(vs, "vs"), (fs, "fs")],
        "backdrop blur composite",
        fresh,
        WGSL,
        |m| Shaders {
            vertex: m[0].clone(),
            fragment: m[1].clone(),
            precompiled: true,
            bypass_dxbc_archive: false,
        },
    )
}

/// The layer blur's vertex stage and its five fragment variants (render/layer_blur.rs `MODES`, the
/// WGSL's `MODE` and `ADDITIVE` overrides each compiled in), when they were compiled from `wgsl`.
pub fn layer_blur<T>(
    device: &rune_gpu::Device,
    wgsl: &str,
    make_pipelines: impl FnOnce(&[rune_gpu::ShaderModule]) -> T,
) -> Option<T> {
    if !enabled() {
        return None;
    }
    let vs = layer_blur_vertex()?;
    let fs = layer_blur_fragments()?;
    let blobs = [
        (vs, "vs"),
        (fs[0], "fs"),
        (fs[1], "fs"),
        (fs[2], "fs"),
        (fs[3], "fs"),
        (fs[4], "fs"),
    ];
    load_modules(
        device,
        &blobs,
        "layer gaussian",
        || compiled_from(wgsl, LAYER_BLUR_DXBC_WGSL_BLAKE3, "layer gaussian"),
        WGSL,
        make_pipelines,
    )
}

paired_dxbc_pass!(
    /// The batched blur-atlas pass (`shaders/blur_atlas.wgsl`).
    blur_atlas,
    blobs_fn = blur_atlas_blobs,
    keys = fx_wgsl::BLUR_ATLAS_DXBC_KEYS,
    lookup = lookup_effects_pair,
    abi_const = BLUR_ATLAS_ABI_MATCHES,
    fresh_const = BLUR_ATLAS_FRESH,
    abi_fn = crate::layers::blur_atlas::blur_atlas_abi_hash(),
    entries = ["vs_blur_atlas", "fs_blur_atlas"],
    what = "blur atlas",
    build_wgsl = fx_wgsl::BLUR_ATLAS_WGSL_BLAKE3,
    rec_wgsl = BLUR_ATLAS_DXBC_WGSL_BLAKE3,
    rec_vs = BLUR_ATLAS_DXBC_VS_BLAKE3,
    rec_fs = BLUR_ATLAS_DXBC_FS_BLAKE3,
    rec_abi = BLUR_ATLAS_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// The batched blur-atlas composite pass (`clip.wgsl` + `shaders/blur_atlas_composite.wgsl`).
    blur_atlas_composite,
    blobs_fn = blur_atlas_composite_blobs,
    keys = fx_wgsl::BLUR_ATLAS_COMPOSITE_DXBC_KEYS,
    lookup = lookup_effects_pair,
    abi_const = BLUR_ATLAS_COMPOSITE_ABI_MATCHES,
    fresh_const = BLUR_ATLAS_COMPOSITE_FRESH,
    abi_fn = crate::variant::windfoil_abi_hash(),
    entries = ["vs_blur_atlas_composite", "fs_blur_atlas_composite"],
    what = "blur atlas composite",
    build_wgsl = fx_wgsl::BLUR_ATLAS_COMPOSITE_WGSL_BLAKE3,
    rec_wgsl = BLUR_ATLAS_COMPOSITE_DXBC_WGSL_BLAKE3,
    rec_vs = BLUR_ATLAS_COMPOSITE_DXBC_VS_BLAKE3,
    rec_fs = BLUR_ATLAS_COMPOSITE_DXBC_FS_BLAKE3,
    rec_abi = BLUR_ATLAS_COMPOSITE_DXBC_ABI_FNV64,
);

macro_rules! paired_inline_dxbc_pass {
    (
        $(#[$doc:meta])*
        $fn_name:ident,
        blobs_fn = $blobs_fn:ident,
        keys = $keys:path,
        abi_const = $abi_const:ident,
        fresh_const = $fresh_const:ident,
        abi_fn = $abi_fn:expr,
        what = $what:literal,
        rec_wgsl = $rec_wgsl:ident,
        rec_vs = $rec_vs:ident,
        rec_fs = $rec_fs:ident,
        rec_abi = $rec_abi:ident $(,)?
    ) => {
        $(#[$doc])*
        pub fn $blobs_fn() -> Option<[&'static [u8]; 2]> {
            lookup_effects_pair($keys)
        }
        pub const $abi_const: bool = ($abi_fn) == $rec_abi;
        const _: () = if rune_render_core::uber_wgsl::REQUIRE_PRECOMPILED_SHADERS {
            assert!(
                $abi_const,
                concat!(
                    "RUNE_REQUIRE_PRECOMPILED_SHADERS is set, and the precompiled DX12 ",
                    $what,
                    " shader was compiled for another pipeline layout: run `scripts/precompile-dxbc-shaders.ps1` on Windows"
                )
            );
            assert!(
                $fresh_const,
                concat!(
                    "RUNE_REQUIRE_PRECOMPILED_SHADERS is set, and the precompiled DX12 ",
                    $what,
                    " shader is missing or stale: run `scripts/precompile-dxbc-shaders.ps1` on Windows"
                )
            );
        };
        pub const $fresh_const: bool = {
            glyph_compact_ready(
                $keys[0].as_bytes(),
                $keys[1].as_bytes(),
                $rec_wgsl,
                $rec_vs,
                $rec_fs,
                $rec_abi,
            ) && $abi_const
        };
        $(#[$doc])*
        pub fn $fn_name(device: &rune_gpu::Device, wgsl: &str) -> Option<Shaders> {
            if !enabled() {
                return None;
            }
            let blobs = $blobs_fn()?;
            load_paired_pass(
                device,
                blobs,
                ["vs", "fs"],
                $what,
                wgsl,
                $abi_fn,
                $rec_wgsl,
                $rec_vs,
                $rec_fs,
                $rec_abi,
                |_| (),
            )
            .map(|(shaders, ())| shaders)
        }
    };
}

paired_inline_dxbc_pass!(
    /// The 5x4 color-matrix filtered backdrop composite pass (`backdrop_blur::filter`).
    backdrop_filter_composite,
    blobs_fn = backdrop_filter_composite_blobs,
    keys = fx_wgsl::BACKDROP_FILTER_COMPOSITE_DXBC_KEYS,
    abi_const = BACKDROP_FILTER_COMPOSITE_ABI_MATCHES,
    fresh_const = BACKDROP_FILTER_COMPOSITE_FRESH,
    abi_fn = crate::backdrop_blur::filter::backdrop_filter_composite_abi_hash(),
    what = "backdrop blur filter composite",
    rec_wgsl = BACKDROP_FILTER_COMPOSITE_DXBC_WGSL_BLAKE3,
    rec_vs = BACKDROP_FILTER_COMPOSITE_DXBC_VS_BLAKE3,
    rec_fs = BACKDROP_FILTER_COMPOSITE_DXBC_FS_BLAKE3,
    rec_abi = BACKDROP_FILTER_COMPOSITE_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// The 2x3 affine and 3x3 perspective layer composite pass (`layers::affine`).
    affine,
    blobs_fn = affine_blobs,
    keys = fx_wgsl::AFFINE_DXBC_KEYS,
    abi_const = AFFINE_ABI_MATCHES,
    fresh_const = AFFINE_FRESH,
    abi_fn = crate::variant::windfoil_abi_hash(),
    what = "affine layer composite",
    rec_wgsl = AFFINE_DXBC_WGSL_BLAKE3,
    rec_vs = AFFINE_DXBC_VS_BLAKE3,
    rec_fs = AFFINE_DXBC_FS_BLAKE3,
    rec_abi = AFFINE_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// The linear-gradient alpha-masked layer composite pass (`layers::mask`).
    layer_mask,
    blobs_fn = layer_mask_blobs,
    keys = fx_wgsl::LAYER_MASK_DXBC_KEYS,
    abi_const = LAYER_MASK_ABI_MATCHES,
    fresh_const = LAYER_MASK_FRESH,
    abi_fn = crate::layers::mask::layer_mask_abi_hash(),
    what = "linear mask layer composite",
    rec_wgsl = LAYER_MASK_DXBC_WGSL_BLAKE3,
    rec_vs = LAYER_MASK_DXBC_VS_BLAKE3,
    rec_fs = LAYER_MASK_DXBC_FS_BLAKE3,
    rec_abi = LAYER_MASK_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// The `ScrollFade::blur` Pass 1 fade-axis Gaussian strip pass (`layers::scroll_fade_blur`).
    scroll_fade_blur_pass1,
    blobs_fn = scroll_fade_blur_pass1_blobs,
    keys = fx_wgsl::SCROLL_FADE_BLUR_PASS1_DXBC_KEYS,
    abi_const = SCROLL_FADE_BLUR_PASS1_ABI_MATCHES,
    fresh_const = SCROLL_FADE_BLUR_PASS1_FRESH,
    abi_fn = crate::layers::scroll_fade_blur::scroll_fade_blur_pass1_abi_hash(),
    what = "scroll fade blur pass1",
    rec_wgsl = SCROLL_FADE_BLUR_PASS1_DXBC_WGSL_BLAKE3,
    rec_vs = SCROLL_FADE_BLUR_PASS1_DXBC_VS_BLAKE3,
    rec_fs = SCROLL_FADE_BLUR_PASS1_DXBC_FS_BLAKE3,
    rec_abi = SCROLL_FADE_BLUR_PASS1_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// The `ScrollFade::blur` Pass 2 cross-axis blur + fade composite pass (`layers::scroll_fade_blur`).
    scroll_fade_blur_composite,
    blobs_fn = scroll_fade_blur_composite_blobs,
    keys = fx_wgsl::SCROLL_FADE_BLUR_COMPOSITE_DXBC_KEYS,
    abi_const = SCROLL_FADE_BLUR_COMPOSITE_ABI_MATCHES,
    fresh_const = SCROLL_FADE_BLUR_COMPOSITE_FRESH,
    abi_fn = crate::layers::scroll_fade_blur::scroll_fade_blur_composite_abi_hash(),
    what = "scroll fade blur composite",
    rec_wgsl = SCROLL_FADE_BLUR_COMPOSITE_DXBC_WGSL_BLAKE3,
    rec_vs = SCROLL_FADE_BLUR_COMPOSITE_DXBC_VS_BLAKE3,
    rec_fs = SCROLL_FADE_BLUR_COMPOSITE_DXBC_FS_BLAKE3,
    rec_abi = SCROLL_FADE_BLUR_COMPOSITE_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// Alpha-cast drop-shadow `R8Unorm` separable Gaussian pass (`layers::drop_shadow`).
    drop_shadow_alpha_blur,
    blobs_fn = drop_shadow_alpha_blur_blobs,
    keys = fx_wgsl::DROP_SHADOW_ALPHA_BLUR_DXBC_KEYS,
    abi_const = DROP_SHADOW_ALPHA_BLUR_ABI_MATCHES,
    fresh_const = DROP_SHADOW_ALPHA_BLUR_FRESH,
    abi_fn = crate::layers::drop_shadow::drop_shadow_alpha_blur_abi_hash(),
    what = "drop shadow alpha blur",
    rec_wgsl = DROP_SHADOW_ALPHA_BLUR_DXBC_WGSL_BLAKE3,
    rec_vs = DROP_SHADOW_ALPHA_BLUR_DXBC_VS_BLAKE3,
    rec_fs = DROP_SHADOW_ALPHA_BLUR_DXBC_FS_BLAKE3,
    rec_abi = DROP_SHADOW_ALPHA_BLUR_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// Alpha-cast drop-shadow composite pass (`layers::drop_shadow`).
    drop_shadow_composite,
    blobs_fn = drop_shadow_composite_blobs,
    keys = fx_wgsl::DROP_SHADOW_COMPOSITE_DXBC_KEYS,
    abi_const = DROP_SHADOW_COMPOSITE_ABI_MATCHES,
    fresh_const = DROP_SHADOW_COMPOSITE_FRESH,
    abi_fn = crate::layers::drop_shadow::drop_shadow_composite_abi_hash(),
    what = "drop shadow composite",
    rec_wgsl = DROP_SHADOW_COMPOSITE_DXBC_WGSL_BLAKE3,
    rec_vs = DROP_SHADOW_COMPOSITE_DXBC_VS_BLAKE3,
    rec_fs = DROP_SHADOW_COMPOSITE_DXBC_FS_BLAKE3,
    rec_abi = DROP_SHADOW_COMPOSITE_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// Inline leaf circular cutout pass (`layers::cutout`).
    cutout,
    blobs_fn = cutout_blobs,
    keys = fx_wgsl::CUTOUT_DXBC_KEYS,
    abi_const = CUTOUT_ABI_MATCHES,
    fresh_const = CUTOUT_FRESH,
    abi_fn = crate::layers::cutout::cutout_abi_hash(),
    what = "inline cutout leaf",
    rec_wgsl = CUTOUT_DXBC_WGSL_BLAKE3,
    rec_vs = CUTOUT_DXBC_VS_BLAKE3,
    rec_fs = CUTOUT_DXBC_FS_BLAKE3,
    rec_abi = CUTOUT_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// Shutter motion-blur layer composite pass (`layers::motion_blur`).
    motion_blur,
    blobs_fn = motion_blur_blobs,
    keys = fx_wgsl::MOTION_BLUR_DXBC_KEYS,
    abi_const = MOTION_BLUR_ABI_MATCHES,
    fresh_const = MOTION_BLUR_FRESH,
    abi_fn = crate::layers::motion_blur::motion_blur_abi_hash(),
    what = "motion blur layer composite",
    rec_wgsl = MOTION_BLUR_DXBC_WGSL_BLAKE3,
    rec_vs = MOTION_BLUR_DXBC_VS_BLAKE3,
    rec_fs = MOTION_BLUR_DXBC_FS_BLAKE3,
    rec_abi = MOTION_BLUR_DXBC_ABI_FNV64,
);
