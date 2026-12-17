//! Precompiled DX12 bytecode loaders for Rune's FX and offscreen-layer passes (`33` stage files
//! across `14` standalone, paired, and inline passes, with hashes recorded in
//! `uber/fx_pass_dxbc_hash.rs`).
//!
//! Mounted from `dxbc::passes` and re-exported transparently until `rune-render-fx` splits into
//! its own crate.

#![forbid(unsafe_code)]

use rune_render_core::dxbc::{
    ABI_MATCHES, Shaders, WGSL, compiled_from, glyph_compact_ready, load_modules,
    load_paired_pass, paired_dxbc_pass,
};
use crate::fx_wgsl;

include!("../uber/fx_pass_dxbc_hash.rs");

pub const LAYER_BLUR_VERTEX: &[u8] = fx_wgsl::LAYER_BLUR_VS_DXBC_BYTES;
pub const BACKDROP_BLUR: [&[u8]; 3] = fx_wgsl::BACKDROP_BLUR_DXBC_BYTES;
pub const BACKDROP_COMPOSITE: [&[u8]; 2] = fx_wgsl::BACKDROP_COMPOSITE_DXBC_BYTES;
pub const LAYER_BLUR_FRAGMENTS: [&[u8]; 5] = fx_wgsl::LAYER_BLUR_FS_DXBC_BYTES;
/// The batched blur-atlas pass (`shaders/blur_atlas.wgsl`): `[vs_blur_atlas, fs_blur_atlas]`.
pub const BLUR_ATLAS: [&[u8]; 2] = fx_wgsl::BLUR_ATLAS_DXBC_BYTES;
/// The batched blur-atlas composite pass (`shaders/blur_atlas_composite.wgsl`): `[vs, fs]`.
pub const BLUR_ATLAS_COMPOSITE: [&[u8]; 2] = fx_wgsl::BLUR_ATLAS_COMPOSITE_DXBC_BYTES;
/// The 5x4 color-matrix filtered backdrop composite pass (`backdrop_blur::filter`): `[vs, fs]`.
pub const BACKDROP_FILTER_COMPOSITE: [&[u8]; 2] = fx_wgsl::BACKDROP_FILTER_COMPOSITE_DXBC_BYTES;
/// The 2x3 affine and 3x3 perspective layer composite pass (`layers::affine`): `[vs, fs]`.
pub const AFFINE: [&[u8]; 2] = fx_wgsl::AFFINE_DXBC_BYTES;
/// The linear-gradient alpha-masked layer composite pass (`layers::mask`): `[vs, fs]`.
pub const LAYER_MASK: [&[u8]; 2] = fx_wgsl::LAYER_MASK_DXBC_BYTES;
/// `ScrollFade::blur` Pass 1 fade-axis Gaussian strip pass (`layers::scroll_fade_blur`): `[vs, fs]`.
pub const SCROLL_FADE_BLUR_PASS1: [&[u8]; 2] = fx_wgsl::SCROLL_FADE_BLUR_PASS1_DXBC_BYTES;
/// `ScrollFade::blur` Pass 2 cross-axis Gaussian + fade composite (`layers::scroll_fade_blur`): `[vs, fs]`.
pub const SCROLL_FADE_BLUR_COMPOSITE: [&[u8]; 2] = fx_wgsl::SCROLL_FADE_BLUR_COMPOSITE_DXBC_BYTES;
/// Alpha-cast drop-shadow `R8Unorm` separable Gaussian pass (`layers::drop_shadow`): `[vs, fs]`.
pub const DROP_SHADOW_ALPHA_BLUR: [&[u8]; 2] = fx_wgsl::DROP_SHADOW_ALPHA_BLUR_DXBC_BYTES;
/// Alpha-cast drop-shadow composite pass (`layers::drop_shadow`): `[vs, fs]`.
pub const DROP_SHADOW_COMPOSITE: [&[u8]; 2] = fx_wgsl::DROP_SHADOW_COMPOSITE_DXBC_BYTES;
/// Inline leaf circular cutout pass (`layers::cutout`): `[vs, fs]`.
pub const CUTOUT: [&[u8]; 2] = fx_wgsl::CUTOUT_DXBC_BYTES;
/// Shutter motion-blur layer composite pass (`layers::motion_blur`): `[vs, fs]`.
pub const MOTION_BLUR: [&[u8]; 2] = fx_wgsl::MOTION_BLUR_DXBC_BYTES;

/// The backdrop blur's down and up passes (render/backdrop_blur.rs): its vertex stage and its
/// `fs_down` and `fs_up` fragment stages, when they were compiled from `wgsl`.
pub fn backdrop_blur<T>(
    device: &rune_gpu::Device,
    wgsl: &str,
    make_pipelines: impl FnOnce(&[rune_gpu::ShaderModule]) -> T,
) -> Option<T> {
    let blobs = [
        (BACKDROP_BLUR[0], "vs"),
        (BACKDROP_BLUR[1], "fs_down"),
        (BACKDROP_BLUR[2], "fs_up"),
    ];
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
        &[(BACKDROP_COMPOSITE[0], "vs"), (BACKDROP_COMPOSITE[1], "fs")],
        "backdrop blur composite",
        fresh,
        WGSL,
        |m| Shaders {
            vertex: m[0].clone(),
            fragment: m[1].clone(),
            precompiled: true,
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
    let blobs = [
        (LAYER_BLUR_VERTEX, "vs"),
        (LAYER_BLUR_FRAGMENTS[0], "fs"),
        (LAYER_BLUR_FRAGMENTS[1], "fs"),
        (LAYER_BLUR_FRAGMENTS[2], "fs"),
        (LAYER_BLUR_FRAGMENTS[3], "fs"),
        (LAYER_BLUR_FRAGMENTS[4], "fs"),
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
    blobs = BLUR_ATLAS,
    abi_const = BLUR_ATLAS_ABI_MATCHES,
    fresh_const = BLUR_ATLAS_FRESH,
    abi_fn = crate::layers::blur_atlas::blur_atlas_abi_hash(),
    entries = ["vs_blur_atlas", "fs_blur_atlas"],
    what = "blur atlas",
    build_wgsl = fx_wgsl::BLUR_ATLAS_WGSL_BLAKE3,
    build_vs = fx_wgsl::BLUR_ATLAS_VS_BLAKE3,
    build_fs = fx_wgsl::BLUR_ATLAS_FS_BLAKE3,
    rec_wgsl = BLUR_ATLAS_DXBC_WGSL_BLAKE3,
    rec_vs = BLUR_ATLAS_DXBC_VS_BLAKE3,
    rec_fs = BLUR_ATLAS_DXBC_FS_BLAKE3,
    rec_abi = BLUR_ATLAS_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// The batched blur-atlas composite pass (`clip.wgsl` + `shaders/blur_atlas_composite.wgsl`).
    blur_atlas_composite,
    blobs = BLUR_ATLAS_COMPOSITE,
    abi_const = BLUR_ATLAS_COMPOSITE_ABI_MATCHES,
    fresh_const = BLUR_ATLAS_COMPOSITE_FRESH,
    abi_fn = crate::variant::windfoil_abi_hash(),
    entries = ["vs_blur_atlas_composite", "fs_blur_atlas_composite"],
    what = "blur atlas composite",
    build_wgsl = fx_wgsl::BLUR_ATLAS_COMPOSITE_WGSL_BLAKE3,
    build_vs = fx_wgsl::BLUR_ATLAS_COMPOSITE_VS_BLAKE3,
    build_fs = fx_wgsl::BLUR_ATLAS_COMPOSITE_FS_BLAKE3,
    rec_wgsl = BLUR_ATLAS_COMPOSITE_DXBC_WGSL_BLAKE3,
    rec_vs = BLUR_ATLAS_COMPOSITE_DXBC_VS_BLAKE3,
    rec_fs = BLUR_ATLAS_COMPOSITE_DXBC_FS_BLAKE3,
    rec_abi = BLUR_ATLAS_COMPOSITE_DXBC_ABI_FNV64,
);

macro_rules! paired_inline_dxbc_pass {
    (
        $(#[$doc:meta])*
        $fn_name:ident,
        blobs = $blobs:ident,
        abi_const = $abi_const:ident,
        fresh_const = $fresh_const:ident,
        abi_fn = $abi_fn:expr,
        what = $what:literal,
        build_vs = $build_vs:path,
        build_fs = $build_fs:path,
        rec_wgsl = $rec_wgsl:ident,
        rec_vs = $rec_vs:ident,
        rec_fs = $rec_fs:ident,
        rec_abi = $rec_abi:ident $(,)?
    ) => {
        pub const $abi_const: bool = ($abi_fn) == $rec_abi;
        const _: () = if rune_render_core::uber_wgsl::REQUIRE_PRECOMPILED_SHADERS {
            assert!(
                $abi_const,
                concat!(
                    "RUNE_REQUIRE_PRECOMPILED_SHADERS is set, and the precompiled DX12 ",
                    $what,
                    " shader was compiled for another pipeline layout: run `cargo run -p rune --example regen_dxbc` on Windows"
                )
            );
            assert!(
                $fresh_const,
                concat!(
                    "RUNE_REQUIRE_PRECOMPILED_SHADERS is set, and the precompiled DX12 ",
                    $what,
                    " shader is missing or stale: run `cargo run -p rune --example regen_dxbc` on Windows"
                )
            );
        };
        pub const $fresh_const: bool = {
            use rune_render_core::uber_wgsl::same;
            glyph_compact_ready($blobs[0], $blobs[1], $rec_wgsl, $rec_vs, $rec_fs, $rec_abi)
                && $abi_const
                && same($build_vs, $rec_vs)
                && same($build_fs, $rec_fs)
        };
        $(#[$doc])*
        pub fn $fn_name(device: &rune_gpu::Device, wgsl: &str) -> Option<Shaders> {
            load_paired_pass(
                device,
                $blobs,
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
    blobs = BACKDROP_FILTER_COMPOSITE,
    abi_const = BACKDROP_FILTER_COMPOSITE_ABI_MATCHES,
    fresh_const = BACKDROP_FILTER_COMPOSITE_FRESH,
    abi_fn = crate::backdrop_blur::filter::backdrop_filter_composite_abi_hash(),
    what = "backdrop blur filter composite",
    build_vs = fx_wgsl::BACKDROP_FILTER_COMPOSITE_VS_BLAKE3,
    build_fs = fx_wgsl::BACKDROP_FILTER_COMPOSITE_FS_BLAKE3,
    rec_wgsl = BACKDROP_FILTER_COMPOSITE_DXBC_WGSL_BLAKE3,
    rec_vs = BACKDROP_FILTER_COMPOSITE_DXBC_VS_BLAKE3,
    rec_fs = BACKDROP_FILTER_COMPOSITE_DXBC_FS_BLAKE3,
    rec_abi = BACKDROP_FILTER_COMPOSITE_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// The 2x3 affine and 3x3 perspective layer composite pass (`layers::affine`).
    affine,
    blobs = AFFINE,
    abi_const = AFFINE_ABI_MATCHES,
    fresh_const = AFFINE_FRESH,
    abi_fn = crate::variant::windfoil_abi_hash(),
    what = "affine layer composite",
    build_vs = fx_wgsl::AFFINE_VS_BLAKE3,
    build_fs = fx_wgsl::AFFINE_FS_BLAKE3,
    rec_wgsl = AFFINE_DXBC_WGSL_BLAKE3,
    rec_vs = AFFINE_DXBC_VS_BLAKE3,
    rec_fs = AFFINE_DXBC_FS_BLAKE3,
    rec_abi = AFFINE_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// The linear-gradient alpha-masked layer composite pass (`layers::mask`).
    layer_mask,
    blobs = LAYER_MASK,
    abi_const = LAYER_MASK_ABI_MATCHES,
    fresh_const = LAYER_MASK_FRESH,
    abi_fn = crate::layers::mask::layer_mask_abi_hash(),
    what = "linear mask layer composite",
    build_vs = fx_wgsl::LAYER_MASK_VS_BLAKE3,
    build_fs = fx_wgsl::LAYER_MASK_FS_BLAKE3,
    rec_wgsl = LAYER_MASK_DXBC_WGSL_BLAKE3,
    rec_vs = LAYER_MASK_DXBC_VS_BLAKE3,
    rec_fs = LAYER_MASK_DXBC_FS_BLAKE3,
    rec_abi = LAYER_MASK_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// The `ScrollFade::blur` Pass 1 fade-axis Gaussian strip pass (`layers::scroll_fade_blur`).
    scroll_fade_blur_pass1,
    blobs = SCROLL_FADE_BLUR_PASS1,
    abi_const = SCROLL_FADE_BLUR_PASS1_ABI_MATCHES,
    fresh_const = SCROLL_FADE_BLUR_PASS1_FRESH,
    abi_fn = crate::layers::scroll_fade_blur::scroll_fade_blur_pass1_abi_hash(),
    what = "scroll fade blur pass1",
    build_vs = fx_wgsl::SCROLL_FADE_BLUR_PASS1_VS_BLAKE3,
    build_fs = fx_wgsl::SCROLL_FADE_BLUR_PASS1_FS_BLAKE3,
    rec_wgsl = SCROLL_FADE_BLUR_PASS1_DXBC_WGSL_BLAKE3,
    rec_vs = SCROLL_FADE_BLUR_PASS1_DXBC_VS_BLAKE3,
    rec_fs = SCROLL_FADE_BLUR_PASS1_DXBC_FS_BLAKE3,
    rec_abi = SCROLL_FADE_BLUR_PASS1_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// The `ScrollFade::blur` Pass 2 cross-axis blur + fade composite pass (`layers::scroll_fade_blur`).
    scroll_fade_blur_composite,
    blobs = SCROLL_FADE_BLUR_COMPOSITE,
    abi_const = SCROLL_FADE_BLUR_COMPOSITE_ABI_MATCHES,
    fresh_const = SCROLL_FADE_BLUR_COMPOSITE_FRESH,
    abi_fn = crate::layers::scroll_fade_blur::scroll_fade_blur_composite_abi_hash(),
    what = "scroll fade blur composite",
    build_vs = fx_wgsl::SCROLL_FADE_BLUR_COMPOSITE_VS_BLAKE3,
    build_fs = fx_wgsl::SCROLL_FADE_BLUR_COMPOSITE_FS_BLAKE3,
    rec_wgsl = SCROLL_FADE_BLUR_COMPOSITE_DXBC_WGSL_BLAKE3,
    rec_vs = SCROLL_FADE_BLUR_COMPOSITE_DXBC_VS_BLAKE3,
    rec_fs = SCROLL_FADE_BLUR_COMPOSITE_DXBC_FS_BLAKE3,
    rec_abi = SCROLL_FADE_BLUR_COMPOSITE_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// Alpha-cast drop-shadow `R8Unorm` separable Gaussian pass (`layers::drop_shadow`).
    drop_shadow_alpha_blur,
    blobs = DROP_SHADOW_ALPHA_BLUR,
    abi_const = DROP_SHADOW_ALPHA_BLUR_ABI_MATCHES,
    fresh_const = DROP_SHADOW_ALPHA_BLUR_FRESH,
    abi_fn = crate::layers::drop_shadow::drop_shadow_alpha_blur_abi_hash(),
    what = "drop shadow alpha blur",
    build_vs = fx_wgsl::DROP_SHADOW_ALPHA_BLUR_VS_BLAKE3,
    build_fs = fx_wgsl::DROP_SHADOW_ALPHA_BLUR_FS_BLAKE3,
    rec_wgsl = DROP_SHADOW_ALPHA_BLUR_DXBC_WGSL_BLAKE3,
    rec_vs = DROP_SHADOW_ALPHA_BLUR_DXBC_VS_BLAKE3,
    rec_fs = DROP_SHADOW_ALPHA_BLUR_DXBC_FS_BLAKE3,
    rec_abi = DROP_SHADOW_ALPHA_BLUR_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// Alpha-cast drop-shadow composite pass (`layers::drop_shadow`).
    drop_shadow_composite,
    blobs = DROP_SHADOW_COMPOSITE,
    abi_const = DROP_SHADOW_COMPOSITE_ABI_MATCHES,
    fresh_const = DROP_SHADOW_COMPOSITE_FRESH,
    abi_fn = crate::layers::drop_shadow::drop_shadow_composite_abi_hash(),
    what = "drop shadow composite",
    build_vs = fx_wgsl::DROP_SHADOW_COMPOSITE_VS_BLAKE3,
    build_fs = fx_wgsl::DROP_SHADOW_COMPOSITE_FS_BLAKE3,
    rec_wgsl = DROP_SHADOW_COMPOSITE_DXBC_WGSL_BLAKE3,
    rec_vs = DROP_SHADOW_COMPOSITE_DXBC_VS_BLAKE3,
    rec_fs = DROP_SHADOW_COMPOSITE_DXBC_FS_BLAKE3,
    rec_abi = DROP_SHADOW_COMPOSITE_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// Inline leaf circular cutout pass (`layers::cutout`).
    cutout,
    blobs = CUTOUT,
    abi_const = CUTOUT_ABI_MATCHES,
    fresh_const = CUTOUT_FRESH,
    abi_fn = crate::layers::cutout::cutout_abi_hash(),
    what = "inline cutout leaf",
    build_vs = fx_wgsl::CUTOUT_VS_BLAKE3,
    build_fs = fx_wgsl::CUTOUT_FS_BLAKE3,
    rec_wgsl = CUTOUT_DXBC_WGSL_BLAKE3,
    rec_vs = CUTOUT_DXBC_VS_BLAKE3,
    rec_fs = CUTOUT_DXBC_FS_BLAKE3,
    rec_abi = CUTOUT_DXBC_ABI_FNV64,
);

paired_inline_dxbc_pass!(
    /// Shutter motion-blur layer composite pass (`layers::motion_blur`).
    motion_blur,
    blobs = MOTION_BLUR,
    abi_const = MOTION_BLUR_ABI_MATCHES,
    fresh_const = MOTION_BLUR_FRESH,
    abi_fn = crate::layers::motion_blur::motion_blur_abi_hash(),
    what = "motion blur layer composite",
    build_vs = fx_wgsl::MOTION_BLUR_VS_BLAKE3,
    build_fs = fx_wgsl::MOTION_BLUR_FS_BLAKE3,
    rec_wgsl = MOTION_BLUR_DXBC_WGSL_BLAKE3,
    rec_vs = MOTION_BLUR_DXBC_VS_BLAKE3,
    rec_fs = MOTION_BLUR_DXBC_FS_BLAKE3,
    rec_abi = MOTION_BLUR_DXBC_ABI_FNV64,
);
