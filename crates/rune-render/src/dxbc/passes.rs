//! Precompiled DX12 bytecode loaders for Rune's standalone built-in passes (non-uber passes
//! compiled by `examples/regen_dxbc.rs`, with hashes recorded in `uber/pass_dxbc_hash.rs`).

#![forbid(unsafe_code)]

use super::{ABI_MATCHES, Shaders, TrackedShader, WGSL, emit_precompiled_fallback, load, load_modules};

// The built-in passes besides the uber shader, compiled by regen_dxbc from their WGSL as wgpu
// would, and the BLAKE3 of the WGSL each came from (`uber/pass_dxbc_hash.rs`).
include!("../uber/pass_dxbc_hash.rs");

pub const ALPHA_VERTEX: &[u8] = include_bytes!("../../shaders/dxbc/alpha.vs.dxbc");
pub const ALPHA_FRAGMENT: &[u8] = include_bytes!("../../shaders/dxbc/alpha.fs.dxbc");
pub const LAYER_BLUR_VERTEX: &[u8] = include_bytes!("../../shaders/dxbc/layer_blur.vs.dxbc");
pub const BACKDROP_BLUR: [&[u8]; 3] = [
    include_bytes!("../../shaders/dxbc/backdrop_blur.vs.dxbc"),
    include_bytes!("../../shaders/dxbc/backdrop_blur.fs_down.dxbc"),
    include_bytes!("../../shaders/dxbc/backdrop_blur.fs_up.dxbc"),
];
pub const BACKDROP_COMPOSITE: [&[u8]; 2] = [
    include_bytes!("../../shaders/dxbc/backdrop_composite.vs.dxbc"),
    include_bytes!("../../shaders/dxbc/backdrop_composite.fs.dxbc"),
];
pub const LAYER_BLUR_FRAGMENTS: [&[u8]; 5] = [
    include_bytes!("../../shaders/dxbc/layer_blur.fs0.dxbc"),
    include_bytes!("../../shaders/dxbc/layer_blur.fs1.dxbc"),
    include_bytes!("../../shaders/dxbc/layer_blur.fs2.dxbc"),
    include_bytes!("../../shaders/dxbc/layer_blur.fs3.dxbc"),
    include_bytes!("../../shaders/dxbc/layer_blur.fs4.dxbc"),
];
/// The 24 B compact gray-glyph pass (`shaders/glyph_compact.wgsl`): `[vs_glyph_compact, fs_glyph_compact]`,
/// empty slices until `regen_dxbc` generates `glyph_compact.vs.dxbc` / `glyph_compact.fs.dxbc`.
pub const GLYPH_COMPACT: [&[u8]; 2] = crate::uber_wgsl::GLYPH_COMPACT_DXBC_BYTES;
/// The 24 B compact dual-source LCD-glyph pass (`shaders/glyph_compact_lcd.wgsl`): `[vs, fs]`.
pub const GLYPH_COMPACT_LCD: [&[u8]; 2] = crate::uber_wgsl::GLYPH_COMPACT_LCD_DXBC_BYTES;
/// The outline-free wide dual-source LCD atlas glyph pass (`shaders/glyph_lcd_atlas.wgsl`): `[vs, fs]`.
pub const GLYPH_LCD_ATLAS: [&[u8]; 2] = crate::uber_wgsl::GLYPH_LCD_ATLAS_DXBC_BYTES;
/// The write-only flat opaque `Kind::Rect` pass (`shaders/rect_opaque.wgsl`): `[vs, fs]`,
/// empty slices until `regen_dxbc` generates `rect_opaque.vs.dxbc` / `rect_opaque.fs.dxbc`.
pub const RECT_OPAQUE: [&[u8]; 2] = crate::uber_wgsl::RECT_OPAQUE_DXBC_BYTES;
/// The fast solid/circular-rounded `Kind::Rect` pass (`shaders/rect_fast.wgsl`): `[vs, fs]`,
/// empty slices until `regen_dxbc` generates `rect_fast.vs.dxbc` / `rect_fast.fs.dxbc`.
pub const RECT_FAST: [&[u8]; 2] = crate::uber_wgsl::RECT_FAST_DXBC_BYTES;
/// The batched blur-atlas pass (`shaders/blur_atlas.wgsl`): `[vs_blur_atlas, fs_blur_atlas]`.
pub const BLUR_ATLAS: [&[u8]; 2] = crate::uber_wgsl::BLUR_ATLAS_DXBC_BYTES;
/// The batched blur-atlas composite pass (`shaders/blur_atlas_composite.wgsl`):
/// `[vs_blur_atlas_composite, fs_blur_atlas_composite]`.
pub const BLUR_ATLAS_COMPOSITE: [&[u8]; 2] = crate::uber_wgsl::BLUR_ATLAS_COMPOSITE_DXBC_BYTES;

/// The straight-alpha pass (render/surface_alpha.rs) from its precompiled stages, when they were
/// compiled from `wgsl` and the driver takes them.
pub fn surface_alpha<T>(
    device: &wgpu::Device,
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

/// Whether a pass's bytecode came from `wgsl` (its `\r\n` read as `\n`, as build.rs reads the
/// uber shader's); says so when it didn't.
fn compiled_from(wgsl: &str, recorded: &str, what: &str) -> bool {
    // Copy the source only when it has a `\r` to normalize; LF-only WGSL hashes as it is.
    let lf: std::borrow::Cow<'_, str> =
        if wgsl.contains('\r') { wgsl.replace("\r\n", "\n").into() } else { wgsl.into() };
    let now = blake3::hash(lf.as_bytes()).to_hex();
    if now.as_str() == recorded {
        return true;
    }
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
    device: &wgpu::Device,
    wgsl: &str,
    make_pipelines: impl FnOnce(&[wgpu::ShaderModule]) -> T,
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
pub fn backdrop_composite(device: &wgpu::Device, wgsl: &str) -> Option<Shaders> {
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
            vertex: TrackedShader::untracked(m[0].clone()),
            fragment: TrackedShader::untracked(m[1].clone()),
        },
    )
}

/// The layer blur's vertex stage and its five fragment variants (render/layer_blur.rs `MODES`, the
/// WGSL's `MODE` and `ADDITIVE` overrides each compiled in), when they were compiled from `wgsl`.
pub fn layer_blur<T>(
    device: &wgpu::Device,
    wgsl: &str,
    make_pipelines: impl FnOnce(&[wgpu::ShaderModule]) -> T,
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

/// Whether the shipped `glyph_compact` DXBC matches compact-glyph's own pipeline ABI
/// (Windfoil group 0 + dynamic 4 KiB style group 1 + 24 B `CompactGlyphInstance` vertex layout).
pub const GLYPH_COMPACT_ABI_MATCHES: bool =
    crate::draw::compact_glyph::glyph_compact_abi_hash() == GLYPH_COMPACT_DXBC_ABI_FNV64;

/// Whether the shipped `glyph_compact_lcd` DXBC matches compact-glyph's pipeline ABI.
pub const GLYPH_COMPACT_LCD_ABI_MATCHES: bool =
    crate::draw::compact_glyph::glyph_compact_abi_hash() == GLYPH_COMPACT_LCD_DXBC_ABI_FNV64;

/// Whether the shipped `glyph_lcd_atlas` DXBC matches Windfoil's group-0 + `UBER_VERTEX_ATTRS` ABI.
pub const GLYPH_LCD_ATLAS_ABI_MATCHES: bool =
    crate::variant::windfoil_abi_hash() == GLYPH_LCD_ATLAS_DXBC_ABI_FNV64;

/// Whether the shipped `rect_opaque` DXBC matches Windfoil's group-0 + `UBER_VERTEX_ATTRS` ABI.
pub const RECT_OPAQUE_ABI_MATCHES: bool =
    crate::variant::windfoil_abi_hash() == RECT_OPAQUE_DXBC_ABI_FNV64;

/// Whether the shipped `rect_fast` DXBC matches Windfoil's group-0 + `UBER_VERTEX_ATTRS` ABI.
pub const RECT_FAST_ABI_MATCHES: bool =
    crate::variant::windfoil_abi_hash() == RECT_FAST_DXBC_ABI_FNV64;

/// Whether the shipped `blur_atlas` DXBC matches `layers::blur_atlas`'s layout ABI.
pub const BLUR_ATLAS_ABI_MATCHES: bool =
    crate::layers::blur_atlas::blur_atlas_abi_hash() == BLUR_ATLAS_DXBC_ABI_FNV64;

/// Whether the shipped `blur_atlas_composite` DXBC matches Windfoil's group-0 + `UBER_VERTEX_ATTRS` ABI.
pub const BLUR_ATLAS_COMPOSITE_ABI_MATCHES: bool =
    crate::variant::windfoil_abi_hash() == BLUR_ATLAS_COMPOSITE_DXBC_ABI_FNV64;

/// Compile-time freshness of `glyph_compact.{vs,fs}.dxbc` against WGSL, stage hashes, and ABI.
pub const GLYPH_COMPACT_FRESH: bool = {
    use crate::uber_wgsl::same;
    glyph_compact_ready(
        GLYPH_COMPACT[0],
        GLYPH_COMPACT[1],
        GLYPH_COMPACT_DXBC_WGSL_BLAKE3,
        GLYPH_COMPACT_DXBC_VS_BLAKE3,
        GLYPH_COMPACT_DXBC_FS_BLAKE3,
        GLYPH_COMPACT_DXBC_ABI_FNV64,
    ) && GLYPH_COMPACT_ABI_MATCHES
        && same(crate::uber_wgsl::GLYPH_COMPACT_WGSL_BLAKE3, GLYPH_COMPACT_DXBC_WGSL_BLAKE3)
        && same(crate::uber_wgsl::GLYPH_COMPACT_VS_BLAKE3, GLYPH_COMPACT_DXBC_VS_BLAKE3)
        && same(crate::uber_wgsl::GLYPH_COMPACT_FS_BLAKE3, GLYPH_COMPACT_DXBC_FS_BLAKE3)
};

/// Compile-time freshness of `glyph_compact_lcd.{vs,fs}.dxbc` against WGSL, stage hashes, and ABI.
pub const GLYPH_COMPACT_LCD_FRESH: bool = {
    use crate::uber_wgsl::same;
    glyph_compact_ready(
        GLYPH_COMPACT_LCD[0],
        GLYPH_COMPACT_LCD[1],
        GLYPH_COMPACT_LCD_DXBC_WGSL_BLAKE3,
        GLYPH_COMPACT_LCD_DXBC_VS_BLAKE3,
        GLYPH_COMPACT_LCD_DXBC_FS_BLAKE3,
        GLYPH_COMPACT_LCD_DXBC_ABI_FNV64,
    ) && GLYPH_COMPACT_LCD_ABI_MATCHES
        && same(crate::uber_wgsl::GLYPH_COMPACT_LCD_WGSL_BLAKE3, GLYPH_COMPACT_LCD_DXBC_WGSL_BLAKE3)
        && same(crate::uber_wgsl::GLYPH_COMPACT_LCD_VS_BLAKE3, GLYPH_COMPACT_LCD_DXBC_VS_BLAKE3)
        && same(crate::uber_wgsl::GLYPH_COMPACT_LCD_FS_BLAKE3, GLYPH_COMPACT_LCD_DXBC_FS_BLAKE3)
};

/// Compile-time freshness of `glyph_lcd_atlas.{vs,fs}.dxbc` against WGSL, stage hashes, and ABI.
pub const GLYPH_LCD_ATLAS_FRESH: bool = {
    use crate::uber_wgsl::same;
    glyph_compact_ready(
        GLYPH_LCD_ATLAS[0],
        GLYPH_LCD_ATLAS[1],
        GLYPH_LCD_ATLAS_DXBC_WGSL_BLAKE3,
        GLYPH_LCD_ATLAS_DXBC_VS_BLAKE3,
        GLYPH_LCD_ATLAS_DXBC_FS_BLAKE3,
        GLYPH_LCD_ATLAS_DXBC_ABI_FNV64,
    ) && GLYPH_LCD_ATLAS_ABI_MATCHES
        && same(crate::uber_wgsl::GLYPH_LCD_ATLAS_WGSL_BLAKE3, GLYPH_LCD_ATLAS_DXBC_WGSL_BLAKE3)
        && same(crate::uber_wgsl::GLYPH_LCD_ATLAS_VS_BLAKE3, GLYPH_LCD_ATLAS_DXBC_VS_BLAKE3)
        && same(crate::uber_wgsl::GLYPH_LCD_ATLAS_FS_BLAKE3, GLYPH_LCD_ATLAS_DXBC_FS_BLAKE3)
};

/// Compile-time freshness of `rect_opaque.{vs,fs}.dxbc` against WGSL, stage hashes, and ABI.
pub const RECT_OPAQUE_FRESH: bool = {
    use crate::uber_wgsl::same;
    glyph_compact_ready(
        RECT_OPAQUE[0],
        RECT_OPAQUE[1],
        RECT_OPAQUE_DXBC_WGSL_BLAKE3,
        RECT_OPAQUE_DXBC_VS_BLAKE3,
        RECT_OPAQUE_DXBC_FS_BLAKE3,
        RECT_OPAQUE_DXBC_ABI_FNV64,
    ) && RECT_OPAQUE_ABI_MATCHES
        && same(crate::uber_wgsl::RECT_OPAQUE_WGSL_BLAKE3, RECT_OPAQUE_DXBC_WGSL_BLAKE3)
        && same(crate::uber_wgsl::RECT_OPAQUE_VS_BLAKE3, RECT_OPAQUE_DXBC_VS_BLAKE3)
        && same(crate::uber_wgsl::RECT_OPAQUE_FS_BLAKE3, RECT_OPAQUE_DXBC_FS_BLAKE3)
};

/// Compile-time freshness of `rect_fast.{vs,fs}.dxbc` against WGSL, stage hashes, and ABI.
pub const RECT_FAST_FRESH: bool = {
    use crate::uber_wgsl::same;
    glyph_compact_ready(
        RECT_FAST[0],
        RECT_FAST[1],
        RECT_FAST_DXBC_WGSL_BLAKE3,
        RECT_FAST_DXBC_VS_BLAKE3,
        RECT_FAST_DXBC_FS_BLAKE3,
        RECT_FAST_DXBC_ABI_FNV64,
    ) && RECT_FAST_ABI_MATCHES
        && same(crate::uber_wgsl::RECT_FAST_WGSL_BLAKE3, RECT_FAST_DXBC_WGSL_BLAKE3)
        && same(crate::uber_wgsl::RECT_FAST_VS_BLAKE3, RECT_FAST_DXBC_VS_BLAKE3)
        && same(crate::uber_wgsl::RECT_FAST_FS_BLAKE3, RECT_FAST_DXBC_FS_BLAKE3)
};

/// Compile-time freshness of `blur_atlas.{vs,fs}.dxbc` against WGSL, stage hashes, and ABI.
pub const BLUR_ATLAS_FRESH: bool = {
    use crate::uber_wgsl::same;
    glyph_compact_ready(
        BLUR_ATLAS[0],
        BLUR_ATLAS[1],
        BLUR_ATLAS_DXBC_WGSL_BLAKE3,
        BLUR_ATLAS_DXBC_VS_BLAKE3,
        BLUR_ATLAS_DXBC_FS_BLAKE3,
        BLUR_ATLAS_DXBC_ABI_FNV64,
    ) && BLUR_ATLAS_ABI_MATCHES
        && same(crate::uber_wgsl::BLUR_ATLAS_WGSL_BLAKE3, BLUR_ATLAS_DXBC_WGSL_BLAKE3)
        && same(crate::uber_wgsl::BLUR_ATLAS_VS_BLAKE3, BLUR_ATLAS_DXBC_VS_BLAKE3)
        && same(crate::uber_wgsl::BLUR_ATLAS_FS_BLAKE3, BLUR_ATLAS_DXBC_FS_BLAKE3)
};

/// Compile-time freshness of `blur_atlas_composite.{vs,fs}.dxbc` against WGSL, stage hashes, and ABI.
pub const BLUR_ATLAS_COMPOSITE_FRESH: bool = {
    use crate::uber_wgsl::same;
    glyph_compact_ready(
        BLUR_ATLAS_COMPOSITE[0],
        BLUR_ATLAS_COMPOSITE[1],
        BLUR_ATLAS_COMPOSITE_DXBC_WGSL_BLAKE3,
        BLUR_ATLAS_COMPOSITE_DXBC_VS_BLAKE3,
        BLUR_ATLAS_COMPOSITE_DXBC_FS_BLAKE3,
        BLUR_ATLAS_COMPOSITE_DXBC_ABI_FNV64,
    ) && BLUR_ATLAS_COMPOSITE_ABI_MATCHES
        && same(crate::uber_wgsl::BLUR_ATLAS_COMPOSITE_WGSL_BLAKE3, BLUR_ATLAS_COMPOSITE_DXBC_WGSL_BLAKE3)
        && same(crate::uber_wgsl::BLUR_ATLAS_COMPOSITE_VS_BLAKE3, BLUR_ATLAS_COMPOSITE_DXBC_VS_BLAKE3)
        && same(crate::uber_wgsl::BLUR_ATLAS_COMPOSITE_FS_BLAKE3, BLUR_ATLAS_COMPOSITE_DXBC_FS_BLAKE3)
};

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
    let lf: std::borrow::Cow<'_, str> =
        if wgsl.contains('\r') { wgsl.replace("\r\n", "\n").into() } else { wgsl.into() };
    blake3::hash(lf.as_bytes()).to_hex().as_str() == recorded_wgsl
        && blake3::hash(vs).to_hex().as_str() == recorded_vs
        && blake3::hash(fs).to_hex().as_str() == recorded_fs
}

fn stage_matches(blob: &[u8], recorded: &str, what: &str, stage: &str) -> bool {
    let now = blake3::hash(blob).to_hex();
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
    device: &wgpu::Device,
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
                vertex: TrackedShader::untracked(m[0].clone()),
                fragment: TrackedShader::untracked(m[1].clone()),
            };
            let pipeline = make_pipeline(&shaders);
            (shaders, pipeline)
        },
    )
}

/// The 24 B compact gray-glyph pass (`shaders/glyph_compact.wgsl`): from precompiled DXBC when
/// present, matching both stage hashes, `wgsl`, and compact-glyph's own ABI, and accepted by the driver.
pub fn glyph_compact<T>(
    device: &wgpu::Device,
    wgsl: &str,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    load_paired_pass(
        device,
        GLYPH_COMPACT,
        ["vs_glyph_compact", "fs_glyph_compact"],
        "compact glyph",
        wgsl,
        crate::draw::compact_glyph::glyph_compact_abi_hash(),
        GLYPH_COMPACT_DXBC_WGSL_BLAKE3,
        GLYPH_COMPACT_DXBC_VS_BLAKE3,
        GLYPH_COMPACT_DXBC_FS_BLAKE3,
        GLYPH_COMPACT_DXBC_ABI_FNV64,
        make_pipeline,
    )
}

/// The 24 B compact dual-source LCD-glyph pass (`shaders/glyph_compact_lcd.wgsl`): from
/// precompiled DXBC when present, matching both stage hashes, `wgsl`, and compact-glyph's ABI.
pub fn glyph_compact_lcd<T>(
    device: &wgpu::Device,
    wgsl: &str,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    load_paired_pass(
        device,
        GLYPH_COMPACT_LCD,
        ["vs_glyph_compact_lcd", "fs_glyph_compact_lcd"],
        "compact LCD glyph",
        wgsl,
        crate::draw::compact_glyph::glyph_compact_abi_hash(),
        GLYPH_COMPACT_LCD_DXBC_WGSL_BLAKE3,
        GLYPH_COMPACT_LCD_DXBC_VS_BLAKE3,
        GLYPH_COMPACT_LCD_DXBC_FS_BLAKE3,
        GLYPH_COMPACT_LCD_DXBC_ABI_FNV64,
        make_pipeline,
    )
}

/// The outline-free wide dual-source LCD atlas glyph pass (`shaders/glyph_lcd_atlas.wgsl`): from
/// precompiled DXBC when present, matching both stage hashes, `wgsl`, and Windfoil's uber ABI.
pub fn glyph_lcd_atlas<T>(
    device: &wgpu::Device,
    wgsl: &str,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    load_paired_pass(
        device,
        GLYPH_LCD_ATLAS,
        ["vs_glyph_lcd_atlas", "fs_glyph_lcd_atlas"],
        "LCD atlas glyph",
        wgsl,
        crate::variant::windfoil_abi_hash(),
        GLYPH_LCD_ATLAS_DXBC_WGSL_BLAKE3,
        GLYPH_LCD_ATLAS_DXBC_VS_BLAKE3,
        GLYPH_LCD_ATLAS_DXBC_FS_BLAKE3,
        GLYPH_LCD_ATLAS_DXBC_ABI_FNV64,
        make_pipeline,
    )
}

/// The write-only flat opaque `Kind::Rect` pass (`shaders/rect_opaque.wgsl`): from precompiled
/// DXBC when present, matching both stage hashes, `wgsl`, and Windfoil's ABI, and accepted by the driver.
pub fn rect_opaque<T>(
    device: &wgpu::Device,
    wgsl: &str,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    load_paired_pass(
        device,
        RECT_OPAQUE,
        ["vs", "fs"],
        "rect opaque",
        wgsl,
        crate::variant::windfoil_abi_hash(),
        RECT_OPAQUE_DXBC_WGSL_BLAKE3,
        RECT_OPAQUE_DXBC_VS_BLAKE3,
        RECT_OPAQUE_DXBC_FS_BLAKE3,
        RECT_OPAQUE_DXBC_ABI_FNV64,
        make_pipeline,
    )
}

/// The fast solid/circular-rounded `Kind::Rect` pass (`shaders/rect_fast.wgsl`): from precompiled
/// DXBC when present, matching both stage hashes, `wgsl`, and Windfoil's ABI, and accepted by the driver.
pub fn rect_fast<T>(
    device: &wgpu::Device,
    wgsl: &str,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    load_paired_pass(
        device,
        RECT_FAST,
        ["vs", "fs"],
        "rect fast",
        wgsl,
        crate::variant::windfoil_abi_hash(),
        RECT_FAST_DXBC_WGSL_BLAKE3,
        RECT_FAST_DXBC_VS_BLAKE3,
        RECT_FAST_DXBC_FS_BLAKE3,
        RECT_FAST_DXBC_ABI_FNV64,
        make_pipeline,
    )
}

/// The batched blur-atlas pass (`shaders/blur_atlas.wgsl`): from precompiled DXBC when present,
/// matching both stage hashes, `wgsl`, and the blur-atlas ABI.
pub fn blur_atlas<T>(
    device: &wgpu::Device,
    wgsl: &str,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    load_paired_pass(
        device,
        BLUR_ATLAS,
        ["vs_blur_atlas", "fs_blur_atlas"],
        "blur atlas",
        wgsl,
        crate::layers::blur_atlas::blur_atlas_abi_hash(),
        BLUR_ATLAS_DXBC_WGSL_BLAKE3,
        BLUR_ATLAS_DXBC_VS_BLAKE3,
        BLUR_ATLAS_DXBC_FS_BLAKE3,
        BLUR_ATLAS_DXBC_ABI_FNV64,
        make_pipeline,
    )
}

/// The batched blur-atlas composite pass (`clip.wgsl` + `shaders/blur_atlas_composite.wgsl`):
/// from precompiled DXBC when present, matching both stage hashes, `wgsl`, and Windfoil's ABI.
pub fn blur_atlas_composite<T>(
    device: &wgpu::Device,
    wgsl: &str,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    load_paired_pass(
        device,
        BLUR_ATLAS_COMPOSITE,
        ["vs_blur_atlas_composite", "fs_blur_atlas_composite"],
        "blur atlas composite",
        wgsl,
        crate::variant::windfoil_abi_hash(),
        BLUR_ATLAS_COMPOSITE_DXBC_WGSL_BLAKE3,
        BLUR_ATLAS_COMPOSITE_DXBC_VS_BLAKE3,
        BLUR_ATLAS_COMPOSITE_DXBC_FS_BLAKE3,
        BLUR_ATLAS_COMPOSITE_DXBC_ABI_FNV64,
        make_pipeline,
    )
}
