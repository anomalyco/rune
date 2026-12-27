//! Precompiled DX12 bytecode loaders for Rune's core standalone built-in passes (`19` stages
//! across `10` non-uber core passes resolved lazily from `rune-gpu`'s `builtin_flat_dx12.dxbc` and
//! `uber_dx12.dxbc` archives, with hashes recorded in `uber/pass_dxbc_hash.rs`).
//!
//! FX and offscreen-layer pass loaders (`33` stage files across `14` passes) live in the sibling
//! `fx_passes.rs` module and are re-exported transparently until `rune-render-fx` splits out.

#![forbid(unsafe_code)]

use super::{
    Shaders, WGSL, emit_precompiled_fallback, enabled, load, load_pair_inner, lookup_flat_dxbc,
    lookup_uber_dxbc,
};

// Core built-in passes besides the uber shader, resolved from `rune-gpu`'s packed DXBC archives,
// and the BLAKE3 digests of each pass's WGSL and archive slices (`uber/pass_dxbc_hash.rs`).
include!("../uber/pass_dxbc_hash.rs");

#[inline]
fn lookup_flat_pair(keys: [&str; 2]) -> Option<[&'static [u8]; 2]> {
    Some([lookup_flat_dxbc(keys[0])?, lookup_flat_dxbc(keys[1])?])
}

#[inline]
fn lookup_uber_pair(keys: [&str; 2]) -> Option<[&'static [u8]; 2]> {
    Some([lookup_uber_dxbc(keys[0])?, lookup_uber_dxbc(keys[1])?])
}

/// Precompiled straight-alpha vertex stage, resolved from `rune-gpu`'s lazy `uber_dx12.dxbc`.
pub fn alpha_vertex() -> Option<&'static [u8]> {
    lookup_uber_dxbc(crate::uber_wgsl::ALPHA_DXBC_KEYS[0])
}

/// Precompiled straight-alpha fragment stage, resolved from `rune-gpu`'s lazy `uber_dx12.dxbc`.
pub fn alpha_fragment() -> Option<&'static [u8]> {
    lookup_uber_dxbc(crate::uber_wgsl::ALPHA_DXBC_KEYS[1])
}

/// The straight-alpha pass (render/surface_alpha.rs) from its precompiled stages, when they were
/// compiled from `wgsl` and the driver takes them.
pub fn surface_alpha<T>(
    device: &rune_gpu::Device,
    wgsl: &str,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    if !enabled() {
        return None;
    }
    load(
        device,
        (alpha_vertex()?, alpha_fragment()?),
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
#[doc(hidden)]
pub fn compiled_from(wgsl: &str, recorded: &str, what: &str) -> bool {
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
    rune_core::eprintln_lossy!("rune: {msg}");
    emit_precompiled_fallback(&msg);
    false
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
    rune_core::eprintln_lossy!("rune: {msg}");
    emit_precompiled_fallback(&msg);
    false
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn load_paired_pass_inner(
    device: &rune_gpu::Device,
    [vs, fs]: [&'static [u8]; 2],
    entries: [&'static str; 2],
    what: &str,
    wgsl: &str,
    abi_now: u64,
    recorded_wgsl: &str,
    recorded_vs: &str,
    recorded_fs: &str,
    recorded_abi: u64,
    make_pipeline: &mut dyn FnMut(&Shaders),
) -> Option<Shaders> {
    if !glyph_compact_ready(vs, fs, recorded_wgsl, recorded_vs, recorded_fs, recorded_abi) {
        return None;
    }
    load_pair_inner(
        device,
        (vs, fs),
        entries,
        what,
        &mut || {
            if abi_now != recorded_abi {
                let msg = format!(
                    "the precompiled DX12 {what} shader was built for another pipeline layout (abi {recorded_abi:#018x}, now {abi_now:#018x}); compiling WGSL. Rebuild it with `cargo run -p rune --example regen_dxbc` on Windows"
                );
                rune_core::eprintln_lossy!("rune: {msg}");
                emit_precompiled_fallback(&msg);
                return false;
            }
            compiled_from(wgsl, recorded_wgsl, what)
                && stage_matches(vs, recorded_vs, what, "vertex")
                && stage_matches(fs, recorded_fs, what, "fragment")
        },
        WGSL,
        make_pipeline,
    )
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
#[inline]
pub fn load_paired_pass<T>(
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
    let mut make_pipeline = Some(make_pipeline);
    let mut pipeline_out = None;
    let shaders = load_paired_pass_inner(
        device,
        blobs,
        entries,
        what,
        wgsl,
        abi_now,
        recorded_wgsl,
        recorded_vs,
        recorded_fs,
        recorded_abi,
        &mut |shaders: &Shaders| {
            if let Some(make) = make_pipeline.take() {
                pipeline_out = Some(make(shaders));
            }
        },
    )?;
    Some((shaders, pipeline_out?))
}

#[macro_export]
#[doc(hidden)]
macro_rules! paired_dxbc_pass {
    (
        $(#[$doc:meta])*
        $fn_name:ident,
        blobs_fn = $blobs_fn:ident,
        keys = $keys:path,
        lookup = $lookup:path,
        abi_const = $abi_const:ident,
        fresh_const = $fresh_const:ident,
        abi_fn = $abi_fn:expr,
        entries = [$vs_entry:literal, $fs_entry:literal],
        what = $what:literal,
        build_wgsl = $build_wgsl:path,
        rec_wgsl = $rec_wgsl:ident,
        rec_vs = $rec_vs:ident,
        rec_fs = $rec_fs:ident,
        rec_abi = $rec_abi:ident $(,)?
    ) => {
        $(#[$doc])*
        pub fn $blobs_fn() -> Option<[&'static [u8]; 2]> {
            $lookup($keys)
        }
        pub const $abi_const: bool = ($abi_fn) == $rec_abi;
        const _: () = if $crate::uber_wgsl::REQUIRE_PRECOMPILED_SHADERS {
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
            use $crate::uber_wgsl::same;
            $crate::dxbc::glyph_compact_ready(
                $keys[0].as_bytes(),
                $keys[1].as_bytes(),
                $rec_wgsl,
                $rec_vs,
                $rec_fs,
                $rec_abi,
            ) && $abi_const
                && same($build_wgsl, $rec_wgsl)
        };
        $(#[$doc])*
        pub fn $fn_name<T>(
            device: &rune_gpu::Device,
            wgsl: &str,
            make_pipeline: impl FnOnce(&$crate::dxbc::Shaders) -> T,
        ) -> Option<($crate::dxbc::Shaders, T)> {
            if !$crate::dxbc::enabled() {
                return None;
            }
            let blobs = $blobs_fn()?;
            $crate::dxbc::load_paired_pass(
                device,
                blobs,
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

#[doc(hidden)]
pub use crate::paired_dxbc_pass;

paired_dxbc_pass!(
    /// The 24 B compact gray-glyph pass (`shaders/glyph_compact.wgsl`).
    glyph_compact,
    blobs_fn = glyph_compact_blobs,
    keys = crate::uber_wgsl::GLYPH_COMPACT_DXBC_KEYS,
    lookup = lookup_uber_pair,
    abi_const = GLYPH_COMPACT_ABI_MATCHES,
    fresh_const = GLYPH_COMPACT_FRESH,
    abi_fn = crate::draw::compact_glyph::glyph_compact_abi_hash(),
    entries = ["vs_glyph_compact", "fs_glyph_compact"],
    what = "compact glyph",
    build_wgsl = crate::uber_wgsl::GLYPH_COMPACT_WGSL_BLAKE3,
    rec_wgsl = GLYPH_COMPACT_DXBC_WGSL_BLAKE3,
    rec_vs = GLYPH_COMPACT_DXBC_VS_BLAKE3,
    rec_fs = GLYPH_COMPACT_DXBC_FS_BLAKE3,
    rec_abi = GLYPH_COMPACT_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// Standalone SIMD32 unfaded 24 B compact gray-glyph pass (`shaders/glyph_compact_unfaded.wgsl`).
    glyph_compact_unfaded,
    blobs_fn = glyph_compact_unfaded_blobs,
    keys = crate::uber_wgsl::GLYPH_COMPACT_UNFADED_DXBC_KEYS,
    lookup = lookup_flat_pair,
    abi_const = GLYPH_COMPACT_UNFADED_ABI_MATCHES,
    fresh_const = GLYPH_COMPACT_UNFADED_FRESH,
    abi_fn = crate::draw::compact_glyph::glyph_compact_abi_hash(),
    entries = ["vs_glyph_compact_unfaded", "fs_glyph_compact_unfaded"],
    what = "compact glyph unfaded",
    build_wgsl = crate::uber_wgsl::GLYPH_COMPACT_UNFADED_WGSL_BLAKE3,
    rec_wgsl = GLYPH_COMPACT_UNFADED_DXBC_WGSL_BLAKE3,
    rec_vs = GLYPH_COMPACT_UNFADED_DXBC_VS_BLAKE3,
    rec_fs = GLYPH_COMPACT_UNFADED_DXBC_FS_BLAKE3,
    rec_abi = GLYPH_COMPACT_UNFADED_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// The 24 B compact dual-source LCD-glyph pass (`shaders/glyph_compact_lcd.wgsl`).
    glyph_compact_lcd,
    blobs_fn = glyph_compact_lcd_blobs,
    keys = crate::uber_wgsl::GLYPH_COMPACT_LCD_DXBC_KEYS,
    lookup = lookup_uber_pair,
    abi_const = GLYPH_COMPACT_LCD_ABI_MATCHES,
    fresh_const = GLYPH_COMPACT_LCD_FRESH,
    abi_fn = crate::draw::compact_glyph::glyph_compact_abi_hash(),
    entries = ["vs_glyph_compact_lcd", "fs_glyph_compact_lcd"],
    what = "compact LCD glyph",
    build_wgsl = crate::uber_wgsl::GLYPH_COMPACT_LCD_WGSL_BLAKE3,
    rec_wgsl = GLYPH_COMPACT_LCD_DXBC_WGSL_BLAKE3,
    rec_vs = GLYPH_COMPACT_LCD_DXBC_VS_BLAKE3,
    rec_fs = GLYPH_COMPACT_LCD_DXBC_FS_BLAKE3,
    rec_abi = GLYPH_COMPACT_LCD_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// Standalone SIMD32 unfaded 24 B compact dual-source LCD pass (`shaders/glyph_compact_lcd_unfaded.wgsl`).
    glyph_compact_lcd_unfaded,
    blobs_fn = glyph_compact_lcd_unfaded_blobs,
    keys = crate::uber_wgsl::GLYPH_COMPACT_LCD_UNFADED_DXBC_KEYS,
    lookup = lookup_uber_pair,
    abi_const = GLYPH_COMPACT_LCD_UNFADED_ABI_MATCHES,
    fresh_const = GLYPH_COMPACT_LCD_UNFADED_FRESH,
    abi_fn = crate::draw::compact_glyph::glyph_compact_abi_hash(),
    entries = ["vs_glyph_compact_lcd_unfaded", "fs_glyph_compact_lcd_unfaded"],
    what = "compact LCD glyph unfaded",
    build_wgsl = crate::uber_wgsl::GLYPH_COMPACT_LCD_UNFADED_WGSL_BLAKE3,
    rec_wgsl = GLYPH_COMPACT_LCD_UNFADED_DXBC_WGSL_BLAKE3,
    rec_vs = GLYPH_COMPACT_LCD_UNFADED_DXBC_VS_BLAKE3,
    rec_fs = GLYPH_COMPACT_LCD_UNFADED_DXBC_FS_BLAKE3,
    rec_abi = GLYPH_COMPACT_LCD_UNFADED_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// Single-source grayscale fallback for packed 3-texel LCD runs (`fs_glyph_compact_lcd_gray`),
    /// sharing `glyph_compact.vs.dxbc`.
    glyph_compact_lcd_gray,
    blobs_fn = glyph_compact_lcd_gray_blobs,
    keys = crate::uber_wgsl::GLYPH_COMPACT_LCD_GRAY_DXBC_KEYS,
    lookup = lookup_uber_pair,
    abi_const = GLYPH_COMPACT_LCD_GRAY_ABI_MATCHES,
    fresh_const = GLYPH_COMPACT_LCD_GRAY_FRESH,
    abi_fn = crate::draw::compact_glyph::glyph_compact_abi_hash(),
    entries = ["vs_glyph_compact", "fs_glyph_compact_lcd_gray"],
    what = "compact LCD glyph gray fallback",
    build_wgsl = crate::uber_wgsl::GLYPH_COMPACT_WGSL_BLAKE3,
    rec_wgsl = GLYPH_COMPACT_LCD_GRAY_DXBC_WGSL_BLAKE3,
    rec_vs = GLYPH_COMPACT_LCD_GRAY_DXBC_VS_BLAKE3,
    rec_fs = GLYPH_COMPACT_LCD_GRAY_DXBC_FS_BLAKE3,
    rec_abi = GLYPH_COMPACT_LCD_GRAY_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// The outline-free wide dual-source LCD atlas glyph pass (`shaders/glyph_lcd_atlas.wgsl`).
    glyph_lcd_atlas,
    blobs_fn = glyph_lcd_atlas_blobs,
    keys = crate::uber_wgsl::GLYPH_LCD_ATLAS_DXBC_KEYS,
    lookup = lookup_uber_pair,
    abi_const = GLYPH_LCD_ATLAS_ABI_MATCHES,
    fresh_const = GLYPH_LCD_ATLAS_FRESH,
    abi_fn = crate::variant::windfoil_abi_hash(),
    entries = ["vs_glyph_lcd_atlas", "fs_glyph_lcd_atlas"],
    what = "LCD atlas glyph",
    build_wgsl = crate::uber_wgsl::GLYPH_LCD_ATLAS_WGSL_BLAKE3,
    rec_wgsl = GLYPH_LCD_ATLAS_DXBC_WGSL_BLAKE3,
    rec_vs = GLYPH_LCD_ATLAS_DXBC_VS_BLAKE3,
    rec_fs = GLYPH_LCD_ATLAS_DXBC_FS_BLAKE3,
    rec_abi = GLYPH_LCD_ATLAS_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// The write-only flat opaque `Kind::Rect` pass (`shaders/rect_opaque.wgsl`).
    rect_opaque,
    blobs_fn = rect_opaque_blobs,
    keys = crate::uber_wgsl::RECT_OPAQUE_DXBC_KEYS,
    lookup = lookup_uber_pair,
    abi_const = RECT_OPAQUE_ABI_MATCHES,
    fresh_const = RECT_OPAQUE_FRESH,
    abi_fn = crate::variant::windfoil_abi_hash(),
    entries = ["vs", "fs"],
    what = "rect opaque",
    build_wgsl = crate::uber_wgsl::RECT_OPAQUE_WGSL_BLAKE3,
    rec_wgsl = RECT_OPAQUE_DXBC_WGSL_BLAKE3,
    rec_vs = RECT_OPAQUE_DXBC_VS_BLAKE3,
    rec_fs = RECT_OPAQUE_DXBC_FS_BLAKE3,
    rec_abi = RECT_OPAQUE_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// The fast solid/circular-rounded `Kind::Rect` pass (`shaders/rect_fast.wgsl`).
    rect_fast,
    blobs_fn = rect_fast_blobs,
    keys = crate::uber_wgsl::RECT_FAST_DXBC_KEYS,
    lookup = lookup_flat_pair,
    abi_const = RECT_FAST_ABI_MATCHES,
    fresh_const = RECT_FAST_FRESH,
    abi_fn = crate::variant::windfoil_abi_hash(),
    entries = ["vs", "fs"],
    what = "rect fast",
    build_wgsl = crate::uber_wgsl::RECT_FAST_WGSL_BLAKE3,
    rec_wgsl = RECT_FAST_DXBC_WGSL_BLAKE3,
    rec_vs = RECT_FAST_DXBC_VS_BLAKE3,
    rec_fs = RECT_FAST_DXBC_FS_BLAKE3,
    rec_abi = RECT_FAST_DXBC_ABI_FNV64,
);

paired_dxbc_pass!(
    /// The fast clamped premultiplied `Kind::Image` pass (`shaders/image_fast.wgsl`).
    image_fast,
    blobs_fn = image_fast_blobs,
    keys = crate::uber_wgsl::IMAGE_FAST_DXBC_KEYS,
    lookup = lookup_uber_pair,
    abi_const = IMAGE_FAST_ABI_MATCHES,
    fresh_const = IMAGE_FAST_FRESH,
    abi_fn = crate::variant::windfoil_abi_hash(),
    entries = ["vs", "fs"],
    what = "image fast",
    build_wgsl = crate::uber_wgsl::IMAGE_FAST_WGSL_BLAKE3,
    rec_wgsl = IMAGE_FAST_DXBC_WGSL_BLAKE3,
    rec_vs = IMAGE_FAST_DXBC_VS_BLAKE3,
    rec_fs = IMAGE_FAST_DXBC_FS_BLAKE3,
    rec_abi = IMAGE_FAST_DXBC_ABI_FNV64,
);

#[cfg(test)]
#[path = "passes_tests.rs"]
mod passes_tests;
