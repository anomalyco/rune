//! Precompiled DX12 bytecode loaders for Rune's standalone built-in passes (non-uber passes
//! compiled by `examples/regen_dxbc.rs`, with hashes recorded in `uber/pass_dxbc_hash.rs`).

#![forbid(unsafe_code)]

use super::{ABI_MATCHES, Shaders, WGSL, emit_precompiled_fallback, load, load_modules};

// The built-in passes besides the uber shader, compiled by regen_dxbc from their WGSL as wgpu
// would, and the BLAKE3 of the WGSL each came from (`uber/pass_dxbc_hash.rs`).
include!("../uber/pass_dxbc_hash.rs");

pub const ALPHA_VERTEX: &[u8] = crate::uber_wgsl::ALPHA_DXBC_BYTES[0];
pub const ALPHA_FRAGMENT: &[u8] = crate::uber_wgsl::ALPHA_DXBC_BYTES[1];
pub const LAYER_BLUR_VERTEX: &[u8] = crate::uber_wgsl::LAYER_BLUR_VS_DXBC_BYTES;
pub const BACKDROP_BLUR: [&[u8]; 3] = crate::uber_wgsl::BACKDROP_BLUR_DXBC_BYTES;
pub const BACKDROP_COMPOSITE: [&[u8]; 2] = crate::uber_wgsl::BACKDROP_COMPOSITE_DXBC_BYTES;
pub const LAYER_BLUR_FRAGMENTS: [&[u8]; 5] = crate::uber_wgsl::LAYER_BLUR_FS_DXBC_BYTES;
/// The 24 B compact gray-glyph pass (`shaders/glyph_compact.wgsl`): `[vs_glyph_compact, fs_glyph_compact]`.
pub const GLYPH_COMPACT: [&[u8]; 2] = crate::uber_wgsl::GLYPH_COMPACT_DXBC_BYTES;
/// Standalone SIMD32 unfaded 24 B compact gray-glyph pass (`shaders/glyph_compact_unfaded.wgsl`).
pub const GLYPH_COMPACT_UNFADED: [&[u8]; 2] = crate::uber_wgsl::GLYPH_COMPACT_UNFADED_DXBC_BYTES;
/// The 24 B compact dual-source LCD-glyph pass (`shaders/glyph_compact_lcd.wgsl`): `[vs, fs]`.
pub const GLYPH_COMPACT_LCD: [&[u8]; 2] = crate::uber_wgsl::GLYPH_COMPACT_LCD_DXBC_BYTES;
/// Standalone SIMD32 unfaded 24 B compact dual-source LCD pass (`shaders/glyph_compact_lcd_unfaded.wgsl`).
pub const GLYPH_COMPACT_LCD_UNFADED: [&[u8]; 2] = crate::uber_wgsl::GLYPH_COMPACT_LCD_UNFADED_DXBC_BYTES;
/// Single-source grayscale fallback for packed 3-texel LCD runs (`fs_glyph_compact_lcd_gray`),
/// sharing `glyph_compact.vs.dxbc`.
pub const GLYPH_COMPACT_LCD_GRAY: [&[u8]; 2] = [
    crate::uber_wgsl::GLYPH_COMPACT_DXBC_BYTES[0],
    crate::uber_wgsl::GLYPH_COMPACT_LCD_GRAY_FS_DXBC_BYTES,
];
/// The outline-free wide dual-source LCD atlas glyph pass (`shaders/glyph_lcd_atlas.wgsl`): `[vs, fs]`.
pub const GLYPH_LCD_ATLAS: [&[u8]; 2] = crate::uber_wgsl::GLYPH_LCD_ATLAS_DXBC_BYTES;
/// The write-only flat opaque `Kind::Rect` pass (`shaders/rect_opaque.wgsl`): `[vs, fs]`.
pub const RECT_OPAQUE: [&[u8]; 2] = crate::uber_wgsl::RECT_OPAQUE_DXBC_BYTES;
/// The fast solid/circular-rounded `Kind::Rect` pass (`shaders/rect_fast.wgsl`): `[vs, fs]`.
pub const RECT_FAST: [&[u8]; 2] = crate::uber_wgsl::RECT_FAST_DXBC_BYTES;
/// The fast clamped premultiplied `Kind::Image` pass (`shaders/image_fast.wgsl`): `[vs, fs]`.
pub const IMAGE_FAST: [&[u8]; 2] = crate::uber_wgsl::IMAGE_FAST_DXBC_BYTES;
/// The batched blur-atlas pass (`shaders/blur_atlas.wgsl`): `[vs_blur_atlas, fs_blur_atlas]`.
pub const BLUR_ATLAS: [&[u8]; 2] = crate::uber_wgsl::BLUR_ATLAS_DXBC_BYTES;
/// The batched blur-atlas composite pass (`shaders/blur_atlas_composite.wgsl`): `[vs, fs]`.
pub const BLUR_ATLAS_COMPOSITE: [&[u8]; 2] = crate::uber_wgsl::BLUR_ATLAS_COMPOSITE_DXBC_BYTES;
/// The 5x4 color-matrix filtered backdrop composite pass (`backdrop_blur::filter`): `[vs, fs]`.
pub const BACKDROP_FILTER_COMPOSITE: [&[u8]; 2] =
    crate::uber_wgsl::BACKDROP_FILTER_COMPOSITE_DXBC_BYTES;
/// The 2x3 affine and 3x3 perspective layer composite pass (`layers::affine`): `[vs, fs]`.
pub const AFFINE: [&[u8]; 2] = crate::uber_wgsl::AFFINE_DXBC_BYTES;
/// The linear-gradient alpha-masked layer composite pass (`layers::mask`): `[vs, fs]`.
pub const LAYER_MASK: [&[u8]; 2] = crate::uber_wgsl::LAYER_MASK_DXBC_BYTES;
/// `ScrollFade::blur` Pass 1 fade-axis Gaussian strip pass (`layers::scroll_fade_blur`): `[vs, fs]`.
pub const SCROLL_FADE_BLUR_PASS1: [&[u8]; 2] =
    crate::uber_wgsl::SCROLL_FADE_BLUR_PASS1_DXBC_BYTES;
/// `ScrollFade::blur` Pass 2 cross-axis Gaussian + fade composite (`layers::scroll_fade_blur`): `[vs, fs]`.
pub const SCROLL_FADE_BLUR_COMPOSITE: [&[u8]; 2] =
    crate::uber_wgsl::SCROLL_FADE_BLUR_COMPOSITE_DXBC_BYTES;
/// Alpha-cast drop-shadow `R8Unorm` separable Gaussian pass (`layers::drop_shadow`): `[vs, fs]`.
pub const DROP_SHADOW_ALPHA_BLUR: [&[u8]; 2] =
    crate::uber_wgsl::DROP_SHADOW_ALPHA_BLUR_DXBC_BYTES;
/// Alpha-cast drop-shadow composite pass (`layers::drop_shadow`): `[vs, fs]`.
pub const DROP_SHADOW_COMPOSITE: [&[u8]; 2] =
    crate::uber_wgsl::DROP_SHADOW_COMPOSITE_DXBC_BYTES;
/// Inline leaf circular cutout pass (`layers::cutout`): `[vs, fs]`.
pub const CUTOUT: [&[u8]; 2] = crate::uber_wgsl::CUTOUT_DXBC_BYTES;
/// Shutter motion-blur layer composite pass (`layers::motion_blur`): `[vs, fs]`.
pub const MOTION_BLUR: [&[u8]; 2] = crate::uber_wgsl::MOTION_BLUR_DXBC_BYTES;

/// The straight-alpha pass (render/surface_alpha.rs) from its precompiled stages, when they were
/// compiled from `wgsl` and the driver takes them.
pub fn surface_alpha<T>(
    device: &rune_gpu::Device,
    wgsl: &str,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    load(
        device,
        (ALPHA_VERTEX, ALPHA_FRAGMENT),
        "straight alpha",
        || compiled_from(wgsl, ALPHA_DXBC_WGSL_BLAKE3, "straight alpha"),
        WGSL,
        make_pipeline,
    )
}

fn parse_b3_sentinel(wgsl: &str) -> Option<&str> {
    let hex = wgsl.strip_prefix("b3:")?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .then_some(hex)
}

fn wgsl_matches_recorded(wgsl: &str, recorded: &str) -> bool {
    if let Some(hex) = parse_b3_sentinel(wgsl) {
        return hex == recorded;
    }
    // Copy the source only when it has a `\r` to normalize; LF-only WGSL hashes as it is.
    let lf: std::borrow::Cow<'_, str> =
        if wgsl.contains('\r') { wgsl.replace("\r\n", "\n").into() } else { wgsl.into() };
    rune_core::blake3::hash(lf.as_bytes()).to_hex().as_str() == recorded
}

/// Whether a pass's bytecode came from `wgsl` (accepting pre-hashed `"b3:<64-hex>"` sentinels
/// and reading `\r\n` as `\n`, as build.rs reads the uber shader's); says so when it didn't.
fn compiled_from(wgsl: &str, recorded: &str, what: &str) -> bool {
    if wgsl_matches_recorded(wgsl, recorded) {
        return true;
    }
    let hashed;
    let now = if let Some(hex) = parse_b3_sentinel(wgsl) {
        hex
    } else {
        let lf: std::borrow::Cow<'_, str> =
            if wgsl.contains('\r') { wgsl.replace("\r\n", "\n").into() } else { wgsl.into() };
        hashed = rune_core::blake3::hash(lf.as_bytes()).to_hex();
        hashed.as_str()
    };
    let msg = format!(
        "the precompiled DX12 {what} shader was built from other WGSL (blake3 {recorded}, now {now}); compiling WGSL. Rebuild it with `cargo run -p rune --example regen_dxbc` on Windows"
    );
    eprintln!("rune: {msg}");
    emit_precompiled_fallback(&msg);
    false
}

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
/// later, each through [`super::checked`].
pub fn backdrop_composite(device: &rune_gpu::Device, wgsl: &str) -> Option<Shaders> {
    let fresh = || {
        ABI_MATCHES && compiled_from(wgsl, BACKDROP_COMPOSITE_DXBC_WGSL_BLAKE3, "backdrop blur composite")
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

/// Pure presence predicate for paired VS+FS precompiled DXBC blobs and recorded metadata.
pub const fn glyph_compact_ready(
    vs: &[u8],
    fs: &[u8],
    recorded_wgsl: &str,
    recorded_vs: &str,
    recorded_fs: &str,
    recorded_abi: u64,
) -> bool {
    !vs.is_empty()
        && !fs.is_empty()
        && !recorded_wgsl.is_empty()
        && !recorded_vs.is_empty()
        && !recorded_fs.is_empty()
        && recorded_abi != 0
}

/// Pure freshness predicate verifying non-empty blobs/metadata, pipeline ABI, WGSL, and both stage hashes.
#[allow(clippy::too_many_arguments)]
pub fn glyph_compact_fresh_for(
    vs: &[u8],
    fs: &[u8],
    wgsl: &str,
    abi_now: u64,
    recorded_wgsl: &str,
    recorded_vs: &str,
    recorded_fs: &str,
    recorded_abi: u64,
) -> bool {
    if !glyph_compact_ready(vs, fs, recorded_wgsl, recorded_vs, recorded_fs, recorded_abi)
        || abi_now != recorded_abi
    {
        return false;
    }
    wgsl_matches_recorded(wgsl, recorded_wgsl)
        && rune_core::blake3::hash(vs).to_hex().as_str() == recorded_vs
        && rune_core::blake3::hash(fs).to_hex().as_str() == recorded_fs
}

fn stage_matches(blob: &[u8], recorded: &str, what: &str, stage: &str) -> bool {
    let now = rune_core::blake3::hash(blob).to_hex();
    if now.as_str() == recorded {
        return true;
    }
    let msg = format!(
        "the precompiled DX12 {what} {stage} bytecode doesn't match its recorded hash (blake3 {recorded}, now {now}); compiling WGSL. Rebuild it with `cargo run -p rune --example regen_dxbc` on Windows"
    );
    eprintln!("rune: {msg}");
    emit_precompiled_fallback(&msg);
    false
}

#[allow(clippy::too_many_arguments)]
fn load_paired_pass<T>(
    device: &rune_gpu::Device,
    blobs: [&'static [u8]; 2],
    entries: [&'static str; 2],
    what: &str,
    wgsl: &str,
    abi_now: u64,
    recorded_wgsl: &str,
    recorded_vs: &str,
    recorded_fs: &str,
    recorded_abi: u64,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    let [vs, fs] = blobs;
    if !glyph_compact_ready(vs, fs, recorded_wgsl, recorded_vs, recorded_fs, recorded_abi) {
        return None;
    }
    let fresh = || {
        if abi_now != recorded_abi {
            let msg = format!(
                "the precompiled DX12 {what} shader was built for another pipeline layout (abi {recorded_abi:#018x}, now {abi_now:#018x}); compiling WGSL. Rebuild it with `cargo run -p rune --example regen_dxbc` on Windows"
            );
            eprintln!("rune: {msg}");
            emit_precompiled_fallback(&msg);
            return false;
        }
        compiled_from(wgsl, recorded_wgsl, what)
            && stage_matches(vs, recorded_vs, what, "vertex")
            && stage_matches(fs, recorded_fs, what, "fragment")
    };
    load_modules(
        device,
        &[(vs, entries[0]), (fs, entries[1])],
        what,
        fresh,
        WGSL,
        |m| {
            let shaders = Shaders {
                vertex: m[0].clone(),
                fragment: m[1].clone(),
                precompiled: true,
            };
            let pipeline = make_pipeline(&shaders);
            (shaders, pipeline)
        },
    )
}

macro_rules! paired_dxbc_pass {
    (
        $(#[$doc:meta])*
        $fn_name:ident,
        blobs = $blobs:ident,
        abi_const = $abi_const:ident,
        fresh_const = $fresh_const:ident,
        abi_fn = $abi_fn:expr,
        entries = [$vs_entry:literal, $fs_entry:literal],
        what = $what:literal,
        build_wgsl = $build_wgsl:path,
        build_vs = $build_vs:path,
        build_fs = $build_fs:path,
        rec_wgsl = $rec_wgsl:ident,
        rec_vs = $rec_vs:ident,
        rec_fs = $rec_fs:ident,
        rec_abi = $rec_abi:ident $(,)?
    ) => {
        pub const $abi_const: bool = ($abi_fn) == $rec_abi;
        const _: () = if crate::uber_wgsl::REQUIRE_PRECOMPILED_SHADERS {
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
            use crate::uber_wgsl::same;
            glyph_compact_ready($blobs[0], $blobs[1], $rec_wgsl, $rec_vs, $rec_fs, $rec_abi)
                && $abi_const
                && same($build_wgsl, $rec_wgsl)
                && same($build_vs, $rec_vs)
                && same($build_fs, $rec_fs)
        };
        $(#[$doc])*
        pub fn $fn_name<T>(
            device: &rune_gpu::Device,
            wgsl: &str,
            make_pipeline: impl FnOnce(&Shaders) -> T,
        ) -> Option<(Shaders, T)> {
            load_paired_pass(
                device,
                $blobs,
                [$vs_entry, $fs_entry],
                $what,
                wgsl,
                $abi_fn,
                $rec_wgsl,
                $rec_vs,
                $rec_fs,
                $rec_abi,
                make_pipeline,
            )
        }
    };
}

paired_dxbc_pass!(
    /// The 24 B compact gray-glyph pass (`shaders/glyph_compact.wgsl`).
    glyph_compact,
    blobs = GLYPH_COMPACT,
    abi_const = GLYPH_COMPACT_ABI_MATCHES,
    fresh_const = GLYPH_COMPACT_FRESH,
    abi_fn = crate::draw::compact_glyph::glyph_compact_abi_hash(),
    entries = ["vs_glyph_compact", "fs_glyph_compact"],
    what = "compact glyph",
    build_wgsl = crate::uber_wgsl::GLYPH_COMPACT_WGSL_BLAKE3,
    build_vs = crate::uber_wgsl::GLYPH_COMPACT_VS_BLAKE3,
    build_fs = crate::uber_wgsl::GLYPH_COMPACT_FS_BLAKE3,
    rec_wgsl = GLYPH_COMPACT_DXBC_WGSL_BLAKE3,
    rec_vs = GLYPH_COMPACT_DXBC_VS_BLAKE3,
    rec_fs = GLYPH_COMPACT_DXBC_FS_BLAKE3,
    rec_abi = GLYPH_COMPACT_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// Standalone SIMD32 unfaded 24 B compact gray-glyph pass (`shaders/glyph_compact_unfaded.wgsl`).
    glyph_compact_unfaded,
    blobs = GLYPH_COMPACT_UNFADED,
    abi_const = GLYPH_COMPACT_UNFADED_ABI_MATCHES,
    fresh_const = GLYPH_COMPACT_UNFADED_FRESH,
    abi_fn = crate::draw::compact_glyph::glyph_compact_abi_hash(),
    entries = ["vs_glyph_compact_unfaded", "fs_glyph_compact_unfaded"],
    what = "compact glyph unfaded",
    build_wgsl = crate::uber_wgsl::GLYPH_COMPACT_UNFADED_WGSL_BLAKE3,
    build_vs = crate::uber_wgsl::GLYPH_COMPACT_UNFADED_VS_BLAKE3,
    build_fs = crate::uber_wgsl::GLYPH_COMPACT_UNFADED_FS_BLAKE3,
    rec_wgsl = GLYPH_COMPACT_UNFADED_DXBC_WGSL_BLAKE3,
    rec_vs = GLYPH_COMPACT_UNFADED_DXBC_VS_BLAKE3,
    rec_fs = GLYPH_COMPACT_UNFADED_DXBC_FS_BLAKE3,
    rec_abi = GLYPH_COMPACT_UNFADED_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// The 24 B compact dual-source LCD-glyph pass (`shaders/glyph_compact_lcd.wgsl`).
    glyph_compact_lcd,
    blobs = GLYPH_COMPACT_LCD,
    abi_const = GLYPH_COMPACT_LCD_ABI_MATCHES,
    fresh_const = GLYPH_COMPACT_LCD_FRESH,
    abi_fn = crate::draw::compact_glyph::glyph_compact_abi_hash(),
    entries = ["vs_glyph_compact_lcd", "fs_glyph_compact_lcd"],
    what = "compact LCD glyph",
    build_wgsl = crate::uber_wgsl::GLYPH_COMPACT_LCD_WGSL_BLAKE3,
    build_vs = crate::uber_wgsl::GLYPH_COMPACT_LCD_VS_BLAKE3,
    build_fs = crate::uber_wgsl::GLYPH_COMPACT_LCD_FS_BLAKE3,
    rec_wgsl = GLYPH_COMPACT_LCD_DXBC_WGSL_BLAKE3,
    rec_vs = GLYPH_COMPACT_LCD_DXBC_VS_BLAKE3,
    rec_fs = GLYPH_COMPACT_LCD_DXBC_FS_BLAKE3,
    rec_abi = GLYPH_COMPACT_LCD_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// Standalone SIMD32 unfaded 24 B compact dual-source LCD pass (`shaders/glyph_compact_lcd_unfaded.wgsl`).
    glyph_compact_lcd_unfaded,
    blobs = GLYPH_COMPACT_LCD_UNFADED,
    abi_const = GLYPH_COMPACT_LCD_UNFADED_ABI_MATCHES,
    fresh_const = GLYPH_COMPACT_LCD_UNFADED_FRESH,
    abi_fn = crate::draw::compact_glyph::glyph_compact_abi_hash(),
    entries = ["vs_glyph_compact_lcd_unfaded", "fs_glyph_compact_lcd_unfaded"],
    what = "compact LCD glyph unfaded",
    build_wgsl = crate::uber_wgsl::GLYPH_COMPACT_LCD_UNFADED_WGSL_BLAKE3,
    build_vs = crate::uber_wgsl::GLYPH_COMPACT_LCD_UNFADED_VS_BLAKE3,
    build_fs = crate::uber_wgsl::GLYPH_COMPACT_LCD_UNFADED_FS_BLAKE3,
    rec_wgsl = GLYPH_COMPACT_LCD_UNFADED_DXBC_WGSL_BLAKE3,
    rec_vs = GLYPH_COMPACT_LCD_UNFADED_DXBC_VS_BLAKE3,
    rec_fs = GLYPH_COMPACT_LCD_UNFADED_DXBC_FS_BLAKE3,
    rec_abi = GLYPH_COMPACT_LCD_UNFADED_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// Single-source grayscale fallback for packed 3-texel LCD runs (`fs_glyph_compact_lcd_gray`),
    /// sharing `glyph_compact.vs.dxbc`.
    glyph_compact_lcd_gray,
    blobs = GLYPH_COMPACT_LCD_GRAY,
    abi_const = GLYPH_COMPACT_LCD_GRAY_ABI_MATCHES,
    fresh_const = GLYPH_COMPACT_LCD_GRAY_FRESH,
    abi_fn = crate::draw::compact_glyph::glyph_compact_abi_hash(),
    entries = ["vs_glyph_compact", "fs_glyph_compact_lcd_gray"],
    what = "compact LCD glyph gray fallback",
    build_wgsl = crate::uber_wgsl::GLYPH_COMPACT_WGSL_BLAKE3,
    build_vs = crate::uber_wgsl::GLYPH_COMPACT_VS_BLAKE3,
    build_fs = crate::uber_wgsl::GLYPH_COMPACT_LCD_GRAY_FS_BLAKE3,
    rec_wgsl = GLYPH_COMPACT_LCD_GRAY_DXBC_WGSL_BLAKE3,
    rec_vs = GLYPH_COMPACT_LCD_GRAY_DXBC_VS_BLAKE3,
    rec_fs = GLYPH_COMPACT_LCD_GRAY_DXBC_FS_BLAKE3,
    rec_abi = GLYPH_COMPACT_LCD_GRAY_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// The outline-free wide dual-source LCD atlas glyph pass (`shaders/glyph_lcd_atlas.wgsl`).
    glyph_lcd_atlas,
    blobs = GLYPH_LCD_ATLAS,
    abi_const = GLYPH_LCD_ATLAS_ABI_MATCHES,
    fresh_const = GLYPH_LCD_ATLAS_FRESH,
    abi_fn = crate::variant::windfoil_abi_hash(),
    entries = ["vs_glyph_lcd_atlas", "fs_glyph_lcd_atlas"],
    what = "LCD atlas glyph",
    build_wgsl = crate::uber_wgsl::GLYPH_LCD_ATLAS_WGSL_BLAKE3,
    build_vs = crate::uber_wgsl::GLYPH_LCD_ATLAS_VS_BLAKE3,
    build_fs = crate::uber_wgsl::GLYPH_LCD_ATLAS_FS_BLAKE3,
    rec_wgsl = GLYPH_LCD_ATLAS_DXBC_WGSL_BLAKE3,
    rec_vs = GLYPH_LCD_ATLAS_DXBC_VS_BLAKE3,
    rec_fs = GLYPH_LCD_ATLAS_DXBC_FS_BLAKE3,
    rec_abi = GLYPH_LCD_ATLAS_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// The write-only flat opaque `Kind::Rect` pass (`shaders/rect_opaque.wgsl`).
    rect_opaque,
    blobs = RECT_OPAQUE,
    abi_const = RECT_OPAQUE_ABI_MATCHES,
    fresh_const = RECT_OPAQUE_FRESH,
    abi_fn = crate::variant::windfoil_abi_hash(),
    entries = ["vs", "fs"],
    what = "rect opaque",
    build_wgsl = crate::uber_wgsl::RECT_OPAQUE_WGSL_BLAKE3,
    build_vs = crate::uber_wgsl::RECT_OPAQUE_VS_BLAKE3,
    build_fs = crate::uber_wgsl::RECT_OPAQUE_FS_BLAKE3,
    rec_wgsl = RECT_OPAQUE_DXBC_WGSL_BLAKE3,
    rec_vs = RECT_OPAQUE_DXBC_VS_BLAKE3,
    rec_fs = RECT_OPAQUE_DXBC_FS_BLAKE3,
    rec_abi = RECT_OPAQUE_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// The fast solid/circular-rounded `Kind::Rect` pass (`shaders/rect_fast.wgsl`).
    rect_fast,
    blobs = RECT_FAST,
    abi_const = RECT_FAST_ABI_MATCHES,
    fresh_const = RECT_FAST_FRESH,
    abi_fn = crate::variant::windfoil_abi_hash(),
    entries = ["vs", "fs"],
    what = "rect fast",
    build_wgsl = crate::uber_wgsl::RECT_FAST_WGSL_BLAKE3,
    build_vs = crate::uber_wgsl::RECT_FAST_VS_BLAKE3,
    build_fs = crate::uber_wgsl::RECT_FAST_FS_BLAKE3,
    rec_wgsl = RECT_FAST_DXBC_WGSL_BLAKE3,
    rec_vs = RECT_FAST_DXBC_VS_BLAKE3,
    rec_fs = RECT_FAST_DXBC_FS_BLAKE3,
    rec_abi = RECT_FAST_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// The fast clamped premultiplied `Kind::Image` pass (`shaders/image_fast.wgsl`).
    image_fast,
    blobs = IMAGE_FAST,
    abi_const = IMAGE_FAST_ABI_MATCHES,
    fresh_const = IMAGE_FAST_FRESH,
    abi_fn = crate::variant::windfoil_abi_hash(),
    entries = ["vs", "fs"],
    what = "image fast",
    build_wgsl = crate::uber_wgsl::IMAGE_FAST_WGSL_BLAKE3,
    build_vs = crate::uber_wgsl::IMAGE_FAST_VS_BLAKE3,
    build_fs = crate::uber_wgsl::IMAGE_FAST_FS_BLAKE3,
    rec_wgsl = IMAGE_FAST_DXBC_WGSL_BLAKE3,
    rec_vs = IMAGE_FAST_DXBC_VS_BLAKE3,
    rec_fs = IMAGE_FAST_DXBC_FS_BLAKE3,
    rec_abi = IMAGE_FAST_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// The batched blur-atlas pass (`shaders/blur_atlas.wgsl`).
    blur_atlas,
    blobs = BLUR_ATLAS,
    abi_const = BLUR_ATLAS_ABI_MATCHES,
    fresh_const = BLUR_ATLAS_FRESH,
    abi_fn = crate::layers::blur_atlas::blur_atlas_abi_hash(),
    entries = ["vs_blur_atlas", "fs_blur_atlas"],
    what = "blur atlas",
    build_wgsl = crate::uber_wgsl::BLUR_ATLAS_WGSL_BLAKE3,
    build_vs = crate::uber_wgsl::BLUR_ATLAS_VS_BLAKE3,
    build_fs = crate::uber_wgsl::BLUR_ATLAS_FS_BLAKE3,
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
    build_wgsl = crate::uber_wgsl::BLUR_ATLAS_COMPOSITE_WGSL_BLAKE3,
    build_vs = crate::uber_wgsl::BLUR_ATLAS_COMPOSITE_VS_BLAKE3,
    build_fs = crate::uber_wgsl::BLUR_ATLAS_COMPOSITE_FS_BLAKE3,
    rec_wgsl = BLUR_ATLAS_COMPOSITE_DXBC_WGSL_BLAKE3,
    rec_vs = BLUR_ATLAS_COMPOSITE_DXBC_VS_BLAKE3,
    rec_fs = BLUR_ATLAS_COMPOSITE_DXBC_FS_BLAKE3,
    rec_abi = BLUR_ATLAS_COMPOSITE_DXBC_ABI_FNV64,
);

/// Loads the precompiled batched blur-atlas composite pass only when `uber_key` uses the
/// precompiled Windfoil uber layout (`BLUR_ATLAS_COMPOSITE` binds Windfoil's group-0 layout with
/// sampler-index SRV `t4`, so `UberKey::Classic` and un-precompiled keys return `None` and compile
/// WGSL instead).
pub fn blur_atlas_composite_for_key<T>(
    device: &rune_gpu::Device,
    uber_key: crate::pipelines::cache::UberKey,
    wgsl: &str,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    if !matches!(uber_key, crate::pipelines::cache::UberKey::Windfoil { precompiled: true }) {
        return None;
    }
    blur_atlas_composite(device, wgsl, make_pipeline)
}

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
        const _: () = if crate::uber_wgsl::REQUIRE_PRECOMPILED_SHADERS {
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
            use crate::uber_wgsl::same;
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
    build_vs = crate::uber_wgsl::BACKDROP_FILTER_COMPOSITE_VS_BLAKE3,
    build_fs = crate::uber_wgsl::BACKDROP_FILTER_COMPOSITE_FS_BLAKE3,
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
    build_vs = crate::uber_wgsl::AFFINE_VS_BLAKE3,
    build_fs = crate::uber_wgsl::AFFINE_FS_BLAKE3,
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
    build_vs = crate::uber_wgsl::LAYER_MASK_VS_BLAKE3,
    build_fs = crate::uber_wgsl::LAYER_MASK_FS_BLAKE3,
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
    build_vs = crate::uber_wgsl::SCROLL_FADE_BLUR_PASS1_VS_BLAKE3,
    build_fs = crate::uber_wgsl::SCROLL_FADE_BLUR_PASS1_FS_BLAKE3,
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
    build_vs = crate::uber_wgsl::SCROLL_FADE_BLUR_COMPOSITE_VS_BLAKE3,
    build_fs = crate::uber_wgsl::SCROLL_FADE_BLUR_COMPOSITE_FS_BLAKE3,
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
    build_vs = crate::uber_wgsl::DROP_SHADOW_ALPHA_BLUR_VS_BLAKE3,
    build_fs = crate::uber_wgsl::DROP_SHADOW_ALPHA_BLUR_FS_BLAKE3,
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
    build_vs = crate::uber_wgsl::DROP_SHADOW_COMPOSITE_VS_BLAKE3,
    build_fs = crate::uber_wgsl::DROP_SHADOW_COMPOSITE_FS_BLAKE3,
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
    build_vs = crate::uber_wgsl::CUTOUT_VS_BLAKE3,
    build_fs = crate::uber_wgsl::CUTOUT_FS_BLAKE3,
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
    build_vs = crate::uber_wgsl::MOTION_BLUR_VS_BLAKE3,
    build_fs = crate::uber_wgsl::MOTION_BLUR_FS_BLAKE3,
    rec_wgsl = MOTION_BLUR_DXBC_WGSL_BLAKE3,
    rec_vs = MOTION_BLUR_DXBC_VS_BLAKE3,
    rec_fs = MOTION_BLUR_DXBC_FS_BLAKE3,
    rec_abi = MOTION_BLUR_DXBC_ABI_FNV64,
);

#[cfg(test)]
#[path = "passes_tests.rs"]
mod passes_tests;
